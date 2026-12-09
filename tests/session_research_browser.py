#!/usr/bin/env python3
"""Chromium research links; --labdesk-dir also exercises the real ledger API against private SQLite."""
import argparse
from contextlib import ExitStack
import importlib.util
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
from urllib.parse import parse_qs, urlencode, urlsplit
from uuid import UUID

from playwright.sync_api import sync_playwright, expect
from history_fixtures import BINARY, Corpus, codex_row, codex_message, isolated_server
from hub_fixtures import Hub, free_port, scoped
from node_auth_fixtures import node_env, TOKEN
from nest_tree_browser import open_item_menu

SID = '15badaae-951a-4fa2-b3fc-d6a7790c95ff'
MOVED = '15badaae-951a-4fa2-b3fc-d6a7790c9600'
REFERENCES = '''请先看M2-E014，再打开（M2-E014/S002）。也可查 `N15-E21/S003` 和 **M1-E01**。

也可查看 N16-E006，打开 `n16-e006 / s001` 和 N16-E006/S002。
研究条目 ENH-D012 和新增项目 ZX-E021/S003。

请查看E011、`e012 / s001` 和 D013。
保留文件 `E011/notes.md`、`E011.json`，以及 xE011、E011/S001/tmp、E011/S001a。

现有链接 [M2-E014](https://example.test/research/M2-E014) 与 https://example.test/?eid=M2-E014。
保留文件 `M2-E014/notes.md`、`M2-E014.json`，以及 xM2-E014、M2-E014/S002/tmp、M2-E014/S002a、ZZ-E014。

```text
M2-E014/S002
E011
```'''
BARE_REFERENCES = '请查看E011、`e012 / s001` 和 D013。另见 M2-E014。'


def retained_moves(corpus, hubroot, current, intermediate, original):
    uid = corpus.uid(MOVED)
    path = corpus.paths[MOVED]
    native = 'codex:' + MOVED
    identities = dict(threads={MOVED: MOVED}, rollouts={}, turns={}, records={}, tool_calls={})
    member = dict(uid=uid, source='codex', sid=MOVED, title='跨机研究会话',
                  cwd='/synthetic/research', agent=False, path=str(path), root=str(corpus.root/'codex'))
    group = dict(selected=uid, members=[member], edges=[], blockers=[])
    operation = str(UUID(int=2))
    receipt = dict(id=operation, uid=uid, target_uid=uid, phase='complete', moving=True,
                   compacted=True, incoming_digest='synthetic move', ownership_sequence=2,
                   selection=dict(uids=[uid], source_node=intermediate, target_node=current),
                   native=dict(databases=[]), metadata_before={}, metadata_after={},
                   plan=dict(version=1, mode='move', group=group, identities=identities,
                             files=[], reference_issues=[]),
                   staged=dict(version=1, mode='move', publishable=True, required_checks=[],
                               identities=identities, reference_issues=[],
                               files=[dict(source=str(path), relative=str(path.relative_to(corpus.root/'codex')),
                                           source_sha256='', sha256='', bytes=0, boundaries={})]))
    journal = corpus.root/'state/transfers'/operation/'operation.json'
    journal.parent.mkdir(parents=True)
    journal.write_text(json.dumps(receipt))
    journals = hubroot/'transfers'
    journals.mkdir()
    for order, source, target, mode, phase in (
        (1, original, intermediate, 'move', 'complete'),
        (2, intermediate, current, 'move', 'complete'),
        (3, 'd'*32, current, 'clone', 'complete'),
        (4, 'e'*32, current, 'move', 'aborted'),
    ):
        operation = str(UUID(int=order))
        request = dict(uid=scoped(source, uid), target_node=target, operation_id=operation)
        result = dict(mode=mode, link_map={uid: native, native: native})
        (journals/f'{operation}.json').write_text(json.dumps(
            dict(request=request, phase=phase, result=result, created_ms=order, move_seq=order)))


def synthetic():
    steps = [{'experiment_id':'E1', 'step_id':f'S{i:03}', 'name':f'步骤 {i} <img src=x onerror=alert(1)> · 分析长标题和跨机器样本',
              'status':'已完成', 'position':i} for i in range(1,8)]
    exps = [dict(experiment_id=f'E{i}', project='synthetic-research', name=f'稳定性验证 {i} · Long experiment title / 中英文样本覆盖和参数敏感性分析',
                 status='研究中', available=True, direct=i<8, steps=steps if i==1 else []) for i in range(1,9)]
    exps[-1]['steps'] = [dict(experiment_id='E8', step_id='S001', name='漏登记实验仍能反查的步骤', status='计划', position=1)]
    def report(rid, available=True):
        return dict(report_id=rid, title=f'研报 {rid} · 中英文长标题 Research report on stability', available=available,
                    project='synthetic-research', experiments=[{'experiment_id':e['experiment_id'],'project':e['project']} for e in exps])
    return dict(status='ok', experiments=exps, reports=[report('R1'),report('R404',False)], related_reports=[report('R2')])


def conversation_links(page, messages, shot, label):
    body = messages.locator('.msg[data-role="assistant"] .mb')
    expect(body).to_contain_text('请先看M2-E014，再打开（M2-E014/S002）。')
    research = body.locator('a[href*="/research-ledger/experiments?"]')
    expect(research).to_have_text([
        'M2-E014', 'M2-E014/S002', 'N15-E21/S003', 'M1-E01',
        'N16-E006', 'n16-e006 / s001', 'N16-E006/S002', 'ENH-D012',
        'E011', 'e012 / s001', 'D013',
    ])
    for link, (project, experiment, step) in zip(research.all(), [
            ('m2', 'M2-E014', None), ('m2', 'M2-E014', 'S002'),
            ('n15.05pq', 'N15-E21', 'S003'), ('m1.05pq', 'M1-E01', None),
            ('n16', 'N16-E006', None), ('n16', 'N16-E006', 'S001'),
            ('n16', 'N16-E006', 'S002'), ('enhance', 'ENH-D012', None),
            ('m2', 'M2-E011', None), ('m2', 'M2-E012', 'S001'), ('m2', 'M2-D013', None)], strict=True):
        with page.expect_popup() as pop:
            link.click()
        popup = pop.value
        expect(popup.get_by_role('heading', name='实验步骤目标页')).to_be_visible()
        params = {'eid': [experiment], 'project': [project]}
        if step:
            params['step'] = [step]
        assert parse_qs(urlsplit(popup.url).query) == params, popup.url
        popup.close()
    expect(body.locator('pre a')).to_have_count(0)
    expect(body.locator('a[data-file-ref]')).to_have_count(4)
    expect(body.locator('a[href^="https://example.test/"]')).to_have_count(2)
    expect(body.locator('a[href*="N15-E21"] code')).to_have_text('N15-E21/S003')
    expect(body.locator('a[href*="M2-E012"] code')).to_have_text('e012 / s001')
    expect(body).to_contain_text('请查看E011、e012 / s001 和 D013。')
    body.scroll_into_view_if_needed()
    shot(label)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',type=Path,default=BINARY)
    parser.add_argument('--screenshots',type=Path)
    parser.add_argument('--labdesk-dir',type=Path)
    args=parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='sessiondock-research-') as temp, sync_playwright() as pw, ExitStack() as stack:
        root=Path(temp); corpus=Corpus(root/'node')
        for sid in (SID,'empty','unregistered',MOVED,'other-record'):
            native_id = MOVED if sid == 'other-record' else sid
            cwd = {SID: '/synthetic/m2/lab/experiments', 'empty': '/synthetic/m2-other',
                   'unregistered': '/synthetic/minute-signals/reports'}.get(sid, '/synthetic/research')
            rows = [codex_row('session_meta',{'id':native_id,'cwd':cwd,'timestamp':'2026-10-13T01:00:00Z'}),
                    codex_message('user','会话研究关联 / Research participation '+sid)]
            if sid == SID:
                rows.append(codex_message('assistant', REFERENCES))
            elif sid in ('empty', 'unregistered'):
                rows.append(codex_message('assistant', BARE_REFERENCES))
            corpus.put(sid,'codex',rows,[])
        node=SimpleNamespace(name='Friendly display name', nid='a'*32, port=free_port(), token=TOKEN)
        intermediate, original = 'b'*32, 'c'*32
        hubroot=root/'hub';hubroot.mkdir()
        retained_moves(corpus, hubroot, node.nid, intermediate, original)
        (corpus.root/'ids').mkdir(); (corpus.root/'ids/node-id').write_text(node.nid+'\n')
        (corpus.root/'proc').mkdir()
        env=node_env(corpus.root,node.port,'127.0.0.0/8'); env['SESSIONDOCK_PROC_ROOT']=str(corpus.root/'proc')
        env['SESSIONDOCK_LABDESK_URL']='/research-ledger/'
        local=stack.enter_context(isolated_server(corpus,args.binary,state_dir=corpus.root/'state',extra_env=env))[0]
        hub=Hub(args.binary.resolve().with_name('sessiondock-hub'),hubroot,[node]);hub.env['SESSIONDOCK_LABDESK_URL']='/research-ledger/';hub.start();stack.callback(hub.stop)
        base=f'http://127.0.0.1:{hub.port}'
        plain=Corpus(root/'plain')
        plain.put(SID,'codex',[codex_row('session_meta',{'id':SID,'cwd':'/synthetic/m2'}),codex_message('user','Standalone session'),
                              codex_message('assistant', REFERENCES)],[])
        standalone=stack.enter_context(isolated_server(plain,args.binary))[0]
        defaultroot=root/'default-hub';defaultroot.mkdir()
        default_hub=Hub(args.binary.resolve().with_name('sessiondock-hub'),defaultroot,[node]);default_hub.start();stack.callback(default_hub.stop)
        client=None
        if args.labdesk_dir:
            sys.path.insert(0,str(args.labdesk_dir))
            spec=importlib.util.spec_from_file_location('research_fixture',args.labdesk_dir/'tests/session_research_fixtures.py')
            fixture=importlib.util.module_from_spec(spec);spec.loader.exec_module(fixture)
            client=stack.enter_context(fixture.research_client('codex:'+SID,node.nid))
        browser=pw.chromium.launch(headless=True);stack.callback(browser.close)
        context=browser.new_context(viewport={'width':1280,'height':1000});stack.callback(context.close)
        page=context.new_page();errors=[];page.on('pageerror',lambda e:errors.append(str(e)))
        mode={'value':'normal'}; requests=[]; held=[]; expected_project={'value':'synthetic-research'}
        moved_registration = {'node': original}
        projects = {'m1.05pq': 'm1', 'm2': 'm2', 'n15.05pq': 'n15', 'n16': 'n16', 'enhance': 'enh'}
        project_dirs = {'n15.05pq': 'minute-signals'}
        project_requests = []
        project_mode = 'hold'

        def route_projects(route):
            project_requests.append(route)
            if project_mode == 'hold':
                return
            if project_mode == 'failure':
                route.fulfill(status=503, json={'error': 'synthetic catalog outage'})
                return
            route.fulfill(json={
                'research_projects': list(projects),
                'projects_meta': {key: {'key': key, 'short': short, 'dir': project_dirs.get(key, key)}
                                  for key, short in projects.items()},
            })

        def route_research(route):
            query=parse_qs(urlsplit(route.request.url).query);requests.append(query)
            if query['session_uid'] == ['codex:'+MOVED]:
                status = ('node_unmapped' if query['node'] == [node.nid] and mode['value'] == 'unmapped'
                          else 'host_mismatch')
                value = synthetic() if query['node'] == [moved_registration['node']] else dict(
                    status=status, experiments=[], reports=[], related_reports=[])
                route.fulfill(json=value)
                return
            assert query['node']==[node.nid],query
            if mode['value']=='hold':
                held.append(route);return
            if mode['value']=='failure':
                route.fulfill(status=503,json={'error':'synthetic outage'});return
            if mode['value']=='authentication':
                route.fulfill(status=401,json={'error':'authentication_required'});return
            if mode['value']=='malformed':
                route.fulfill(json={});return
            params={k:v[0] for k,v in query.items()}
            if mode['value']=='mismatch':params['node']='b'*32
            if mode['value']=='unmapped':params['node']='c'*32
            if client:
                response=client.get('/api/session-research',params=params)
                if response.status_code==200 and response.json().get('experiments'):
                    expected_project['value']=response.json()['experiments'][0]['project']
                route.fulfill(status=response.status_code,body=response.content,content_type='application/json');return
            status={'mismatch':'host_mismatch','unmapped':'node_unmapped'}.get(mode['value'])
            if not status and query['session_uid']!=['codex:'+SID]:status='ok' if query['session_uid']==['codex:empty'] else 'unregistered'
            route.fulfill(json=dict(status=status,experiments=[],reports=[],related_reports=[]) if status else synthetic())
        context.route('**/research-ledger/api/session-research?*',route_research)
        projects_pattern = '**/research-ledger/api/overview'
        context.route(projects_pattern, route_projects)
        context.route('**/research-ledger/experiments?*',lambda r:r.fulfill(content_type='text/html; charset=utf-8',body='<h1>实验步骤目标页</h1>'))
        context.route('**/research-ledger/reports?*',lambda r:r.fulfill(content_type='text/html',body='<h1>研报目标页</h1>'))
        def shot(name):
            if args.screenshots:
                args.screenshots.mkdir(parents=True,exist_ok=True);page.screenshot(path=str(args.screenshots/(name+'.png')),full_page=True)
        def open_info(sid=SID, url=base):
            uid=corpus.uid(sid) if url==local else scoped(node.nid,corpus.uid(sid))
            page.goto(url+'/session-info.html?'+urlencode({'uid':uid}))
            expect(page.locator('#info-summary')).to_be_visible()
        for url,uid in [(standalone,plain.uid(SID)),(f'http://127.0.0.1:{default_hub.port}',scoped(node.nid,corpus.uid(SID)))]:
            page.goto(url+'/session-info.html?'+urlencode({'uid':uid}))
            expect(page.locator('#info-summary')).to_be_visible()
            page.locator('#info-refresh').click();expect(page.locator('#info-refresh')).to_be_enabled()
            expect(page.locator('#info-research')).to_be_hidden()
            assert requests==[],requests
            caps=page.evaluate('SessionDockCapabilities.config')
            assert caps['research'] is False and caps['labdesk_url'] is None,caps
            page.goto(url+'/?'+urlencode({'sid':uid}))
            body = page.locator('#msgs .msg[data-role="assistant"] .mb')
            expect(body).to_contain_text('请先看M2-E014，再打开（M2-E014/S002）。')
            expect(body.locator('a')).to_have_count(6)  # Two existing web links and four file links.
            expect(body).to_contain_text('请查看E011、e012 / s001 和 D013。')
            assert project_requests == []
        shot('disabled')
        page.clock.install()
        page.goto(base)
        expect(page.locator(f'#side .item[data-uid="{scoped(node.nid,corpus.uid(SID))}"]')).to_be_visible()
        open_item_menu(page,scoped(node.nid,corpus.uid(SID)))
        assert page.locator('#item-menu [data-act="info"]').count() == 0
        page.keyboard.press('Escape')
        with page.expect_request(projects_pattern):
            page.locator(f'#side .item[data-uid="{scoped(node.nid,corpus.uid(SID))}"]').locator('.body').click()
        body = page.locator('#msgs .msg[data-role="assistant"] .mb')
        expect(body).to_contain_text('研究条目 ENH-D012 和新增项目 ZX-E021/S003。')
        expect(body.get_by_role('link', name='N16-E006', exact=True)).to_have_count(0)
        expect(body).to_contain_text('请查看E011、e012 / s001 和 D013。')
        assert len(project_requests) == 1
        project_mode = 'normal'
        initial = project_requests.pop()
        route_projects(initial)
        conversation_links(page, page.locator('#msgs'), shot, 'chat-hub-wide-light')
        added = body.get_by_role('link', name='ZX-E021/S003', exact=True)
        expect(added).to_have_count(0)
        projects['zx-research'] = 'zx'
        with page.expect_response(projects_pattern):
            page.clock.fast_forward(61_000)
        expect(added).to_be_visible()
        with page.expect_popup() as opened:
            added.click()
        popup = opened.value
        expect(popup.get_by_role('heading', name='实验步骤目标页')).to_be_visible()
        assert parse_qs(urlsplit(popup.url).query) == {
            'eid': ['ZX-E021'], 'project': ['zx-research'], 'step': ['S003'],
        }
        popup.close()
        if args.screenshots:
            body.screenshot(path=str(args.screenshots / 'chat-hub-project-added-message.png'))
        project_mode = 'failure'
        with page.expect_response(projects_pattern) as failed:
            page.clock.fast_forward(61_000)
        assert failed.value.status == 503
        expect(added).to_be_visible()
        expect(body.get_by_role('link', name='E011', exact=True)).to_be_visible()
        project_mode = 'normal'
        projects.pop('zx-research')
        with page.expect_response(projects_pattern):
            page.clock.fast_forward(61_000)
        expect(added).to_have_count(0)
        expect(body).to_contain_text('ZX-E021/S003')
        assert requests == [], requests
        page.locator('#a-info').click()
        expect(page.frame_locator('#session-content-view iframe').locator('#info-summary')).to_be_visible()
        page.goto(page.locator('#session-content-view iframe').evaluate('e => e.src').replace('embedded=1', 'embedded=0'), wait_until='networkidle')
        expect(page.locator('#research-count')).to_have_text('实验 8 · 步骤 8 · 研报 2')
        assert requests[-1]['session_uid']==['codex:'+SID]
        expect(page.locator('#research-content img')).to_have_count(0)
        expect(page.locator('#research-content')).not_to_contain_text('Private step body')
        expect(page.locator('#research-content a').filter(has_text='R404')).to_have_count(0)
        expect(page.locator('#research-content')).to_contain_text('研报记录不可用')
        expect(page.locator('a').filter(has_text='S008')).to_have_count(0)
        first=page.locator('.si-research-experiment').first
        first.locator(':scope > summary').click();expect(first.locator('.si-research-steps')).to_be_hidden()
        first.locator(':scope > summary').click();expect(first.locator('.si-research-steps')).to_be_visible()
        first.locator('.si-research-overflow > summary').click()
        expect(first.locator('a').filter(has_text='S007')).to_be_visible()
        page.locator('#research-content > .si-research-overflow > summary').click()
        expect(page.locator('#research-content')).to_contain_text('通过步骤关联')
        expect(page.locator('a').filter(has_text='漏登记实验仍能反查')).to_be_visible()
        page.locator('.si-research-related > summary').click()
        expect(page.locator('.si-research-related')).to_contain_text('不计入上方研报数量')
        for title,params,path in [('E1 ·',{'eid':['E1'],'project':[expected_project['value']]},'/research-ledger/experiments'),
                                  ('S001 · 步骤',{'eid':['E1'],'project':[expected_project['value']],'step':['S001']},'/research-ledger/experiments'),
                                  ('R1 ·',{'rid':['R1'],'project':[expected_project['value']]},'/research-ledger/reports')]:
            with page.expect_popup() as pop:page.locator('#research-content a').filter(has_text=title).first.click()
            popup=pop.value;popup.wait_for_load_state();assert urlsplit(popup.url).path==path;assert parse_qs(urlsplit(popup.url).query)==params;popup.close()
        shot('expanded')
        open_info()
        for width,theme in [(1280,'light'),(1280,'dark'),(390,'light'),(390,'dark')]:
            page.set_viewport_size({'width':width,'height':1000});page.evaluate('theme=>document.documentElement.dataset.theme=theme',theme)
            expect(page.locator('#research-count')).to_have_text('实验 8 · 步骤 8 · 研报 2')
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'),(width,theme)
            shot(f'research-{width}-{theme}')
        mode['value']='failure';page.locator('#info-refresh').click()
        expect(page.locator('#research-status')).to_contain_text('以下保留上次结果');shot('refresh-error')
        mode['value']='normal';page.locator('#research-retry').click();expect(page.locator('#research-retry')).to_be_hidden()
        expect(page.locator('#research-status')).to_have_text('')
        for state,text in [('mismatch','机器与当前会话不同'),('unmapped','尚未配置'),('authentication','认证不可用'),('malformed','无效结果')]:
            mode['value']=state;open_info();expect(page.locator('#research-status')).to_contain_text(text);expect(page.locator('#research-content a')).to_have_count(0);shot(state)
        mode['value']='hold';open_info();expect(page.locator('#research-status')).to_have_text('正在读取研究关联…')
        expect(page.locator('#info-predecessors')).to_be_visible();shot('loading')
        mode['value']='normal';route_research(held.pop());expect(page.locator('#research-count')).to_have_text('实验 8 · 步骤 8 · 研报 2')
        mode['value']='failure';open_info();expect(page.locator('#research-status')).to_contain_text('暂时无法加载')
        expect(page.locator('#info-predecessors')).to_be_visible();shot('first-load-error')
        mode['value']='normal';page.locator('#research-retry').click();expect(page.locator('#research-count')).to_have_text('实验 8 · 步骤 8 · 研报 2')
        open_info('empty');expect(page.locator('#research-status')).to_contain_text('尚无已登记');shot('empty')
        open_info('unregistered');expect(page.locator('#research-status')).to_contain_text('尚未登记');shot('unregistered')
        open_info(url=local);expect(page.locator('#research-count')).to_have_text('实验 8 · 步骤 8 · 研报 2')
        page.set_viewport_size({'width':390,'height':844})
        page.emulate_media(color_scheme='dark')
        page.goto(local+'/?'+urlencode({'sid':corpus.uid(SID)}))
        conversation_links(page, page.locator('#msgs'), shot, 'chat-node-mobile-dark')
        page.goto(base+'/?'+urlencode({'sid':scoped(node.nid,corpus.uid('unregistered'))}))
        body = page.locator('#msgs .msg[data-role="assistant"] .mb')
        research = body.locator('a[href*="/research-ledger/experiments?"]')
        expect(research).to_have_text(['E011', 'e012 / s001', 'D013', 'M2-E014'])
        with page.expect_popup() as opened:
            research.nth(1).click()
        popup = opened.value
        expect(popup.get_by_role('heading', name='实验步骤目标页')).to_be_visible()
        assert parse_qs(urlsplit(popup.url).query) == {
            'eid': ['N15-E012'], 'project': ['n15.05pq'], 'step': ['S001'],
        }
        popup.close()
        shot('chat-hub-second-project-mobile-dark')
        project_dirs.pop('n15.05pq')
        with page.expect_response(projects_pattern):
            page.clock.fast_forward(61_000)
        expect(research).to_have_text(['M2-E014'])
        expect(body).to_have_text(BARE_REFERENCES.replace('`', ''))
        page.goto(base+'/?'+urlencode({'sid':scoped(node.nid,corpus.uid('empty'))}))
        expect(research).to_have_text(['M2-E014'])
        expect(body).to_have_text(BARE_REFERENCES.replace('`', ''))
        shot('chat-hub-unmatched-project-mobile-dark')
        for sid, url, registration, expected_nodes, width, theme in (
            (MOVED, base, original, [node.nid, intermediate, original], 1280, 'light'),
            (MOVED, local, intermediate, [node.nid, intermediate], 390, 'dark'),
            ('other-record', base, original, [node.nid], 390, 'dark'),
            ('other-record', local, intermediate, [node.nid], 1280, 'light'),
            (MOVED, base, node.nid, [node.nid], 1280, 'dark'),
        ):
            page.set_viewport_size({'width':width,'height':1000})
            modes = ('normal', 'unmapped') if sid == MOVED and registration != node.nid else ('normal',)
            for lookup_mode in modes:
                mode['value']=lookup_mode
                moved_registration['node']=registration
                start=len(requests)
                open_info(sid, url)
                page.evaluate('theme=>document.documentElement.dataset.theme=theme',theme)
                if sid == MOVED:
                    expect(page.locator('#research-count')).to_have_text('实验 8 · 步骤 8 · 研报 2')
                else:
                    expect(page.locator('#research-status')).to_contain_text('机器与当前会话不同')
                assert requests[start:] == [dict(session_uid=['codex:'+MOVED], node=[nid])
                                             for nid in expected_nodes], requests[start:]
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
            shot(f'move-{sid == MOVED}-{url == base}-{registration[0]}')
        assert not errors,errors
        print('PASS research browser: native node + Hub lookup, retained moves, same-SID record isolation, current registration priority, associations, links, folds, themes, errors/retry and empty states',flush=True)


if __name__=='__main__':main()
