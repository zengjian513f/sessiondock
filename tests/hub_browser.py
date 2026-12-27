#!/usr/bin/env python3
"""The hub page: `sessiondock-hub` in front of three fake nodes.

Machine filter chips, per-machine nesting under the hub namespace (identical native ids on
different machines never cross-nest), NDJSON search with visible progress and a per-machine
failure (chip color + title, no layout-shifting banner), a session opened through the proxy
with media and SSE, the settings page (untick, tick back, drag to reorder, keyboard reorder)
and the `sessiondock.hub.<path>.` storage prefix.
Fake nodes only (`tests/hub_fake_node.py`); no CLI, no session root.
"""
from __future__ import annotations


import argparse
import json
import os
from pathlib import Path
import re
import tempfile
from urllib.parse import parse_qs, urlsplit

from browser_runtime import choose_toolbar_option, open_directory_filter
from playwright.sync_api import expect, sync_playwright

from hub_fixtures import REPO, FakeNode, Hub

CHROMIUM = Path.home() / ".cache/ms-playwright/chromium-1234/chrome-linux64/chrome"
NID = {"a": "a" * 32, "b": "b" * 32, "c": "c" * 32}
FILTER_HINT = "点击选择或取消；右键或长按只选此项，再操作同一项恢复上次多选"
ROWS_JS = """() => { const byUid = new Map(S.sessions.map(s => [s.uid, s]));
  return [...document.querySelectorAll('#side .item')].map(n => ({
    uid: n.dataset.uid || null, depth: +n.dataset.depth, caret: !!n.querySelector('.nest-caret'),
    node: byUid.get(n.dataset.uid)?.node_id || ''})); }"""


def scoped(nid, uid):
    source, tail = uid.split(":", 1)
    return f"{source}:{nid}~{tail}"


class Injector:
    """Adds one spawned child row per machine at the browser boundary: the fixture serves one
    session per node, and nesting is decided by the page from `nest_parent` + `node_id`."""

    def __init__(self):
        self.on = False

    def handle(self, route):
        if not self.on or "/api/sessions" not in route.request.url or route.request.method != "GET":
            return route.continue_()
        # This fixture edits a complete snapshot at the browser boundary.
        # Keep it independent of the negotiated list transport.
        headers = {key: value for key, value in route.request.headers.items()
                   if key.lower() != 'x-sessiondock-list'}
        response = route.fetch(headers=headers)
        data = response.json() if response.ok else None
        if not isinstance(data, dict) or data.get("unchanged") or "sessions" not in data:
            return route.fulfill(response=response)
        children = []
        for row in data["sessions"]:
            if row.get("sid") != "same-native-id":
                continue
            children.append({**row, "uid": scoped(row["node_id"], "claude:child-of-same"), "sid": "child-sid",
                             "title": row["node_name"] + " child", "nest_parent": {"source": "claude", "sid": "same-native-id"}})
        data["sessions"].extend(children)
        data["sig"] = str(data.get("sig")) + "-nested"
        route.fulfill(status=response.status, headers={"content-type": "application/json"}, body=json.dumps(data))


def check_tree_capabilities(browser, hub, nodes, screenshot):
    """All three machines are online. The third predates per-node tree flags."""
    unsupported, source, legacy = nodes
    unsupported.set(term_capabilities={"session_transfer": False, "session_delete_tree": False,
                                      "session_delete_tree_sources": []})
    source.set(term_capabilities={"session_transfer": True, "session_clone_local_codex": False,
                                 "session_delete_tree": True, "session_delete_tree_sources": ["codex"]})
    try:
        for width, theme in ((1280, "light"), (390, "dark")):
            context = browser.new_context(viewport={"width": width, "height": 900},
                                          color_scheme=theme, service_workers="block")
            try:
                page = context.new_page()
                page.route("**/api/session/transfer/tree", lambda route: route.fulfill(json={
                    "selection": True, "sessions": [{"source": "claude", "sid": "same-native-id",
                        "uid": scoped(source.nid, "claude:same-file-hash"), "title": "NodeB"}]}))
                page.goto(f"http://127.0.0.1:{hub.port}/", wait_until="domcontentloaded")
                page.wait_for_function("id => Nodes.capabilities[id]?.session_transfer === false", arg=unsupported.nid)

                def row(node):
                    uid = scoped(node.nid, "claude:same-file-hash")
                    return page.locator(f'#side .item[data-uid="{uid}"]')

                row(unsupported).click()
                expect(page.locator("#a-clone-group")).to_have_attribute("aria-disabled", "true")
                expect(page.locator("#a-delete-tree")).to_have_attribute("aria-disabled", "true")
                if page.locator("#detail .mobile-back").is_visible():
                    page.locator("#detail .mobile-back").click()
                move = page.locator('#item-menu [data-act="clone"]')
                delete = page.locator('#item-menu [data-act="delete-tree"]')
                row(unsupported).click(button="right")
                expect(move).to_have_attribute("title", "源机器不支持迁移会话树。")
                expect(delete).to_have_attribute("title", "此节点尚未启用删除会话树。")
                if screenshot:
                    page.screenshot(path=Path(screenshot).with_stem(f"tree-disabled-{width}"))
                move.click(force=True)
                delete.click(force=True)
                expect(page.locator("#clone-group-dialog, #delete-tree-dialog")).to_have_count(0)
                page.keyboard.press("Escape")
                row(legacy).click(button="right")
                expect(move).to_be_enabled()
                expect(delete).to_be_enabled()
                page.keyboard.press("Escape")
                row(source).click(button="right")
                expect(delete).to_have_attribute("title", "此会话来源尚不支持整棵树移入回收站。")
                move.click()
                page.locator("#transfer-target").click()
                options = page.locator("#transfer-target-options")
                disabled = options.locator(f'[data-value="{unsupported.nid}"]')
                expect(disabled).to_be_disabled()
                expect(disabled).to_contain_text("不支持迁移")
                expect(options.locator(f'[data-value="{legacy.nid}"]')).to_be_enabled()
                if screenshot:
                    page.screenshot(path=Path(screenshot).with_stem(f"transfer-targets-{width}"))
            finally:
                context.close()
    finally:
        unsupported.pop("term_capabilities")
        source.pop("term_capabilities")


def check_live_during_node_restart(browser, hub, nodes, screenshot):
    managed, external = nodes[:2]
    native_uid = "agy:restart-test"
    row = managed.state()["row"]
    managed_uid = scoped(managed.nid, native_uid)
    external_uid = scoped(external.nid, external.state()["row"]["uid"])
    for width, theme in ((1280, "light"), (390, "dark")):
        managed.set(row={**row, "uid": native_uid, "source": "agy", "turn": "working"},
                    live={"uids": [native_uid], "tmux_uids": [native_uid]})
        external.set(live={"uids": [external.state()["row"]["uid"]]})
        context = browser.new_context(viewport={"width": width, "height": 900}, color_scheme=theme)
        try:
            page = context.new_page()
            page.goto(f"http://127.0.0.1:{hub.port}/", wait_until="domcontentloaded")
            managed_row = page.locator(f'#side .item[data-uid="{managed_uid}"]')
            other_dot = page.locator(f'#side .item[data-uid="{external_uid}"] .item-status')
            dot = managed_row.locator(".item-status")
            header = page.locator("#dlive")
            expect(dot).to_have_class(re.compile(r"visible tmux.*turn-working"))
            expect(other_dot).to_be_visible()
            managed_row.click()
            expect(header).to_have_class(re.compile(r"visible tmux.*turn-working"))

            managed.set(offline=True)
            expect(header).to_have_attribute("title", "运行状态暂不可用 · 上次确认运行中", timeout=20000)
            expect(header).to_have_class(re.compile(r"\blive-unconfirmed\b"))
            expect(header).not_to_have_class(re.compile(r"\bturn-working\b"))
            expect(page.locator("#conversation-status [role=status]")).to_have_text("状态待确认")
            expect(dot).to_have_class(re.compile(r"\blive-unconfirmed\b"))
            expect(dot).to_have_class(re.compile(r"\btmux\b"))
            expect(other_dot).not_to_have_class(re.compile(r"\blive-unconfirmed\b"))
            assert page.evaluate("uid => !S.live.has(uid) && !S.liveTmux.has(uid)", managed_uid)
            if screenshot:
                page.screenshot(path=Path(screenshot).with_stem(f"live-{width}-detail"))
            if width < 720:
                page.locator("#detail .mobile-back").click()
            expect(dot).to_be_visible()
            expect(other_dot).to_be_visible()
            if screenshot:
                page.screenshot(path=Path(screenshot).with_stem(f"live-{width}-list"))

            managed.set(offline=False)
            expect(dot).to_have_class(re.compile(r"visible tmux.*turn-working"), timeout=25000)
            if width < 720:
                managed_row.click()
            expect(header).to_have_class(re.compile(r"visible tmux.*turn-working"))
            managed.set(live={})
            expect(header).to_have_attribute("title", "会话已退出", timeout=15000)
            expect(header).to_be_hidden()
            expect(dot).to_be_hidden()
        finally:
            context.close()
            managed.set(offline=False, row=row, live={})
            external.set(live={})
    print("PASS Hub live status: managed node outage, healthy peer, recovery and confirmed exit", flush=True)


def check_linked_reload(browser, hub, nodes, screenshot):
    """Runtime rows arrive first, while the linked reload's catalog is held."""
    base = f"http://127.0.0.1:{hub.port}/"
    target = f'#side .item[data-uid="{scoped(NID["b"], "claude:same-file-hash")}"]'
    for node, count in zip(nodes, (4, 5, 4)):
        node.set(pending=[{"name": f"launch-{i}", "source": ("codex", "kiro", "claude", "shell")[i % 4],
                           "title": f"Launch receipt {node.name} {i}", "cwd": "/same/project",
                           "started": 1796220000 + i} for i in range(count)])
    try:
        for width, theme in ((1280, "light"), (390, "dark")):
            context = browser.new_context(viewport={"width": width, "height": 900},
                                          color_scheme=theme, service_workers="block")
            try:
                page = context.new_page()
                page.goto(base, wait_until="domcontentloaded")
                page.locator(target).click()
                expect(page.locator('#detail')).to_contain_text('reply NodeB')

                held, reads = [], []
                pattern = re.compile(r'/api/sessions(?:\?.*)?$')

                def hold_catalog(route):
                    reads.append(parse_qs(urlsplit(route.request.url).query))
                    if not held:
                        held.append(route)
                    else:
                        route.continue_()

                page.route(pattern, hold_catalog)
                page.reload(wait_until="domcontentloaded")
                page.wait_for_function('T.listLoaded && !T.listRequest && T.pending.length === 13')
                assert len(reads) == 1 and 'force' not in reads[0], reads
                if width >= 720:
                    # Exercise a real sidebar re-render while receipts are ready.
                    page.locator('#livecount').click()
                    page.locator('#allcount').click()
                    expect(page.locator('#side .spin')).to_have_text('正在扫描会话…')
                else:
                    expect(page.locator('#detail .spin')).to_have_text('正在读取会话…')
                expect(page.locator('#side .item')).to_have_count(0)
                expect(page.locator('#session-total')).to_have_text('–', use_inner_text=False)
                if screenshot:
                    page.screenshot(path=Path(screenshot).with_stem(f'reload-{width}-waiting'))
                held[0].continue_()
                expect(page.locator('#detail')).to_contain_text('reply NodeB')
                assert all('force' not in query for query in reads), reads
                if width < 720:
                    page.locator('#detail .mobile-back').click()
                expect(page.locator('#side .item[data-uid^="tmux:"]')).to_have_count(13)
                expect(page.locator('#side .item[data-uid^="claude:"]')).to_have_count(3)
                expect(page.locator('#session-total')).to_have_text('16')
                if screenshot:
                    page.screenshot(path=Path(screenshot).with_stem(f'reload-{width}-ready'))
                page.locator(target).click()
                expect(page.locator('#detail')).to_contain_text('reply NodeB')

                if width >= 720:
                    # The first cached inventory can miss a newly recorded link,
                    # including when the sidebar is already in full-list mode.
                    page.locator('#nest-flat').click()
                    page.unroute(pattern, hold_catalog)
                    reads.clear()

                    def miss_first_catalog(route):
                        query = parse_qs(urlsplit(route.request.url).query)
                        reads.append(query)
                        if len(reads) != 1:
                            return route.continue_()
                        headers = {key: value for key, value in route.request.headers.items()
                                   if key.lower() != 'x-sessiondock-list'}
                        response = route.fetch(headers=headers)
                        data = response.json()
                        data['sessions'] = [row for row in data['sessions'] if row['node_id'] != NID['b']]
                        data['sig'] += '-before-record'
                        route.fulfill(json=data)

                    page.route(pattern, miss_first_catalog)
                    page.reload(wait_until="domcontentloaded")
                    expect(page.locator('#detail')).to_contain_text('reply NodeB')
                    expect(page.locator(target)).to_be_visible()
                    assert 'force' not in reads[0] and any(q.get('force') == ['1'] for q in reads[1:]), reads
            finally:
                context.close()
    finally:
        for node in nodes:
            node.set(pending=[])
    print('PASS linked reload waits for the catalog, and forces a refresh only for a missing target', flush=True)


def check_directory_view(browser, hub, screenshot=None):
    context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
    page = context.new_page()
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    temporary = False

    def directories(route):
        headers = {key: value for key, value in route.request.headers.items()
                   if key.lower() != 'x-sessiondock-list'}
        response = route.fetch(headers=headers)
        data = response.json()
        for row in data.get("sessions", []):
            if temporary and row.get("node_id") in (NID["a"], NID["b"]):
                row["cwd"] = f'/tmp/{row["node_name"]}/project'
            elif row.get("node_id") == NID["c"]:
                row["cwd"] = "/other/project"
            if row.get("node_id") == NID["b"]:
                row["updated"] = "2026-09-08T00:00:00Z"
        route.fulfill(json=data)

    context.route("**/api/sessions*", directories)
    page.goto(f"http://127.0.0.1:{hub.port}/", wait_until="networkidle")
    page.wait_for_function("S.sessions.length === 3 && T.listLoaded")
    assert page.evaluate('S.view === "date" && S.childMode === "hidden" && S.off.size === 0')
    expect(page.locator('#side > .group')).to_have_count(2)
    choose_toolbar_option(page, 'view', 'tree')
    expect(page.locator('#side > .group')).to_have_count(3)
    page.get_by_role('button', name='按目录聚合', exact=True).click()
    expect(page.locator('#side > .group')).to_have_count(2)
    shared = page.locator('#side > .group[data-key="/same/project"]')
    expect(shared.locator('.gname')).to_have_text('/same/project')
    expect(shared.locator('.gcount')).to_have_text('2')
    expect(shared.locator('.item .node-badge')).to_have_text(['NodeB', 'NodeA'])
    expect(page.locator('#side > .group[data-key="/other/project"] .gcount')).to_have_text('1')
    shared.locator('.item').first.click(button='right')
    page.locator('#item-menu [data-act=pick]').click()
    shared.locator('.ghead-pick').click()
    expect(page.locator('#side-picked')).to_have_text('已选 2 项')
    shared.locator('.ghead').click()
    expect(shared.locator('.item')).to_have_count(0)
    expect(shared.locator('.ghead-pick')).to_be_checked()
    page.locator('#side-pick-cancel').click()
    expect(shared.locator('.item')).to_have_count(0)
    page.reload(wait_until='networkidle')
    page.wait_for_function('S.sessions.length === 3 && T.listLoaded')
    expect(page.locator('#view [data-v=directory]')).to_have_class('on')
    expect(shared.locator('.item')).to_have_count(0)
    shared.locator('.ghead').click()
    page.locator('#q').fill('NodeB')
    expect(shared.locator('.gcount')).to_have_text('1')
    expect(shared.locator('.item .node-badge')).to_have_text('NodeB')
    page.locator('#q').fill('')
    page.get_by_role('button', name='NodeA 1', exact=True).click()
    expect(shared.locator('.gcount')).to_have_text('1')
    page.get_by_role('button', name='NodeA 1', exact=True).click()
    expect(shared.locator('.gcount')).to_have_text('2')
    page.locator('#directory-filter').evaluate("""button => {
        button.addEventListener('click', () => {
            const menu = document.getElementById('directory-filter-menu');
            button.dataset.openedWithOptions = String(!menu.hidden
                && menu.querySelectorAll('input[type=checkbox]').length === 2
                && document.activeElement?.id === 'directory-filter-query');
        }, {once: true});
    }""")
    menu = open_directory_filter(page)
    expect(page.locator('#directory-filter')).to_have_attribute('data-opened-with-options', 'true')
    expect(menu.get_by_role('checkbox')).to_have_count(2)
    query = menu.get_by_role('searchbox', name='筛选目录路径')
    query.fill('SAME/PRO')
    expect(menu.get_by_role('checkbox')).to_have_count(1)
    expect(shared.locator('.item .node-badge')).to_have_text(['NodeB', 'NodeA'])
    if screenshot:
        path = Path(screenshot)
        page.screenshot(path=str(path.with_stem(path.stem + '-directory-filter')), full_page=True)
    shared_check = menu.get_by_role('checkbox', name='/same/project', exact=True)
    shared_check.click(button='right')
    expect(menu.get_by_role('checkbox', checked=True)).to_have_count(1)
    query.clear()
    expect(menu.get_by_role('checkbox')).to_have_count(2)
    expect(menu.get_by_role('checkbox', checked=True)).to_have_count(1)
    expect(shared.locator('.item .node-badge')).to_have_text(['NodeB', 'NodeA'])
    expect(page.locator('#side > .group')).to_have_count(1)
    page.keyboard.press('Escape')
    page.get_by_role('button', name='NodeA 1', exact=True).click()
    expect(shared.locator('.item .node-badge')).to_have_text(['NodeB'])
    page.get_by_role('button', name='NodeA 1', exact=True).click()
    page.reload(wait_until='networkidle')
    expect(page.locator('#side > .group')).to_have_count(1)
    menu = open_directory_filter(page)
    expect(menu.get_by_role('checkbox', name='/other/project', exact=True)).not_to_be_checked()
    shared_check.click(button='right')
    expect(menu.get_by_role('checkbox', checked=True)).to_have_count(2)
    expect(page.locator('#directory-filter')).to_have_attribute('aria-description', '显示所有文件夹')
    expect(page.locator('#side > .group')).to_have_count(2)
    page.keyboard.press('Escape')
    shared.locator(f'.item[data-uid="{scoped(NID["b"], "claude:same-file-hash")}"]').click()
    expect(page.locator('#detail')).to_contain_text('reply NodeB')
    menu = open_directory_filter(page)
    menu.get_by_role('checkbox', name='/same/project', exact=True).uncheck()
    expect(shared).to_have_count(0)
    page.reload(wait_until='domcontentloaded')
    expect(page.locator('#detail')).to_contain_text('reply NodeB')
    expect(shared).to_have_count(0)
    menu = open_directory_filter(page)
    expect(menu.get_by_role('checkbox', name='/same/project', exact=True)).not_to_be_checked()
    menu.get_by_role('button', name='全选', exact=True).click()
    page.keyboard.press('Escape')
    choose_toolbar_option(page, 'view', 'tree')
    expect(page.locator('#side > .group')).to_have_count(3)
    page.set_viewport_size({'width': 390, 'height': 844})
    page.get_by_role('button', name='按目录聚合', exact=True).click()
    expect(page.locator('#side > .group')).to_have_count(2)

    temporary = True
    page.goto(f"http://127.0.0.1:{hub.port}/", wait_until="domcontentloaded")
    expect(page.locator('#side > .group')).to_have_count(3)
    menu = open_directory_filter(page)
    expect(menu.get_by_role('checkbox')).to_have_count(2)
    menu.get_by_role('checkbox', name='/other/project', exact=True).uncheck()
    query.fill('/TMP')
    expect(menu.get_by_role('checkbox')).to_have_count(1)
    expect(menu.get_by_role('checkbox', name='/tmp/...', exact=True)).to_be_checked()
    expect(page.locator('#side > .group .gname')).to_have_text(
        ['/tmp/NodeB/project', '/tmp/NodeA/project'])
    if screenshot:
        path = Path(screenshot)
        page.screenshot(path=str(path.with_stem(path.stem + '-directory-tmp')), full_page=True)
    page.keyboard.press('Escape')
    page.get_by_role('button', name='NodeA 1', exact=True).click()
    expect(page.locator('#side > .group .gname')).to_have_text(['/tmp/NodeB/project'])
    assert not errors, errors
    context.close()


def check_trash_order(browser, hub, nodes):
    # The newest deletion belongs to the first node, regardless of the order
    # in which Hub receives node responses.
    for node, stamp, title, deleted_at in zip(
        nodes, (1792507478, 1792334678, 1792421078),
        ("NodeA recent", "NodeB old", "Vega middle"),
        ("2026-10-20T14:44:38Z", "2026-10-18T14:44:38Z", "2026-10-19T14:44:38Z"),
    ):
        node.set(trash_items=[{"id": f"claude/{node.name}-trash", "uid": "claude:same-file-hash",
                               "source": "claude", "title": title, "cwd": "/same/project",
                               "origin": "/same/file", "deleted_at": deleted_at,
                               "deleted_ts": stamp, "size": 10, "restorable": True}])
    context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
    try:
        page = context.new_page()
        errors = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.goto(f"http://127.0.0.1:{hub.port}/", wait_until="networkidle")
        page.locator("#trash").click()
        expect(page.locator("#trash-list .trash-item")).to_have_count(3)
        expect(page.locator("#trash-list .trash-title span")).to_have_text(
            ["NodeA recent", "Vega middle", "NodeB old"])
        shots = os.environ.get("SESSIONDOCK_TEST_SHOTS")
        if shots:
            Path(shots).mkdir(parents=True, exist_ok=True)
            page.screenshot(path=str(Path(shots) / "hub-trash-order.png"))
        assert not errors, errors
    finally:
        context.close()
        for node in nodes:
            node.pop("trash_items")


def seed_search_moves(root):
    transfers = root / "transfers"
    transfers.mkdir(mode=0o700)
    # These operations have the same creation time and reverse lexical IDs.
    # Only their durable completion positions describe A → B → C.
    for operation, sequence, source, target in (
        ("move-z", 1, "a", "b"),
        ("move-a", 2, "b", "c"),
    ):
        path = transfers / f"{operation}.json"
        path.write_text(json.dumps({
            "created_ms": 2, "move_seq": sequence, "phase": "complete", "bytes_sent": 0, "bytes_total": 0,
            "request": {"uid": scoped(NID[source], "claude:same-file-hash"),
                        "target_node": NID[target], "operation_id": operation},
            "result": {"mode": "move", "link_map": {"claude:same-native-id": "claude:same-native-id"}},
        }))
        path.chmod(0o600)


def check_moved_search(browser, hub, node):
    original = node.state()["row"]
    local_parent = {"source": "claude", "sid": "same-native-id"}
    expected = {**local_parent, "node_id": NID["c"]}
    node.set(row={**original, "sid": "search-child", "title": "Moved parent's child",
                  "nest_parent": local_parent}, search_matches=True)
    child_uid = scoped(node.nid, original["uid"])
    context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
    try:
        page = context.new_page()
        page.add_init_script("""(() => {
          const originalFetch = window.fetch;
          window.fetch = async (...args) => {
            const response = await originalFetch(...args);
            if (response.headers.get('Content-Type')?.includes('application/x-ndjson')) {
              window.movedSearchBody = response.clone().text();
            }
            return response;
          };
        })()""")
        page.goto(f"http://127.0.0.1:{hub.port}/", wait_until="networkidle")
        page.wait_for_function("T.listLoaded && Nodes.list.length === 3")
        field = page.locator("#q")
        field.fill("needle")
        for partial in (False, True):
            node.set(search_error=partial)
            seq = page.locator("#stat").get_attribute("data-seq")
            with page.expect_response(lambda r: "/api/search?" in r.url and "progress=1" in r.url) as response:
                field.press("Enter")
            page.wait_for_function("(seq) => document.querySelector('#stat').getAttribute('data-seq') !== seq",
                                   arg=seq)
            stream = response.value
            assert stream.ok, stream.status
            events = [json.loads(line) for line in page.evaluate("window.movedSearchBody").splitlines()]
            assert events[-1]["type"] == "result", events
            result = events[-1]["data"]
            batches = [row for event in events if event["type"] == "matches"
                       for row in event["results"] if row["uid"] == child_uid]
            assert [row["nest_parent"] for row in batches] == [expected, expected], events
            ordinary = page.evaluate("(url) => fetch(url).then(r => r.json())",
                                     stream.url.replace("&progress=1", ""))
            assert result["partial"] == ordinary["partial"] == partial
            assert result["results"] == ordinary["results"], (result, ordinary)
            assert next(row for row in result["results"] if row["uid"] == child_uid)["nest_parent"] == expected
            assert page.evaluate("(uid) => S.results.find(row => row.uid === uid).nest_parent",
                                 child_uid) == expected
            child = page.locator(f'#side .item[data-uid="{child_uid}"]')
            expect(child).to_be_visible()
            expect(child).to_have_attribute("data-depth", "1")
            parent_uid = scoped(NID["c"], original["uid"])
            assert child.evaluate("row => row.previousElementSibling?.dataset.uid") == parent_uid
            shots = os.environ.get("SESSIONDOCK_TEST_SHOTS")
            if shots:
                Path(shots).mkdir(parents=True, exist_ok=True)
                state = "partial" if partial else "complete"
                page.screenshot(path=str(Path(shots) / f"hub-moved-search-{state}.png"))
        print("PASS moved parent agrees in JSON, both NDJSON matches and final result, including partial search",
              flush=True)
    finally:
        context.close()
        node.set(row=original)
        node.pop("search_matches", "search_error")


def check_search_submit(page, *, touch=False, screenshot=None):
    q = page.locator("#q")
    q.fill("needle")
    expect(page.locator("#side-search-label")).to_have_text("筛选结果")
    expect(page.locator("#side-search-count")).to_have_text("0 条")
    submit = page.get_by_role("button", name="搜正文", exact=True)
    expect(submit).to_be_in_viewport()
    if screenshot:
        path = Path(screenshot)
        page.screenshot(path=path.with_stem(path.stem + "-search-filter"))
    submit_search = submit.tap if touch else submit.click
    with page.expect_request(lambda r: "/api/search?" in r.url):
        submit_search()
    expect(page.locator("#side-search-label")).to_have_text("搜索结果")
    expect(page.locator("#side-search-count")).to_have_text("3 条")
    expect(page.locator("#search-progress")).to_be_hidden()
    assert {r["node_name"] for r in page.evaluate("S.results")} == {"NodeA", "NodeB", "Vega"}
    if screenshot:
        page.screenshot(path=path.with_stem(path.stem + "-search-fulltext"))


def check_page(page, nodes, hub, screenshot=None):
    a, b, vega = nodes
    page.wait_for_function(('S.sessions.length === 3 && Nodes.list.length === 3 && !!Nodes.capabilities["' + NID["b"] + '"]'))
    assert page.evaluate("SessionDockCapabilities.namespace") == "sessiondock.hub./."
    assert page.evaluate("STORAGE_PREFIX") == "sessiondock.hub./."
    assert page.evaluate("document.querySelector('meta[name=sessiondock-mode]').content") == "hub"
    expect(page).to_have_title("会话管理")
    side = page.locator("#side").inner_text()
    assert all(name in side for name in ("NodeA", "NodeB", "Vega")), side
    assert len(set(page.evaluate("S.sessions.map(s => s.uid)"))) == 3
    page.wait_for_function('document.querySelector("#session-total").textContent === "3"')
    # Typing a machine name filters the hub list locally, without Enter.
    search_requests = []
    page.on('request', lambda request: search_requests.append(request.url)
            if '/api/search?' in request.url else None)
    page.locator('#q').fill('NodeB')
    expect(page.locator('#side-search-count')).to_have_text('1 条')
    expect(page.locator('#side .item')).to_have_count(1)
    assert page.locator('#side .item').get_attribute('data-uid').startswith('claude:' + NID['b'] + '~')
    assert not search_requests, search_requests
    page.locator('#q').fill('')
    expect(page.locator('#side .item')).to_have_count(3)
    # Right-click can move between single machines, then restore the last multi-selection.
    node_a = page.get_by_role("button", name="NodeA 1", exact=True)
    node_b = page.get_by_role("button", name="NodeB 1", exact=True)
    node_c = page.get_by_role("button", name="Vega 1", exact=True)
    node_c.click()
    node_b.click(button="right")
    expect(page.locator("#session-total")).to_have_text("1")
    expect(page.locator("#side .item")).to_contain_text("NodeB session")
    node_a.click(button="right")
    expect(page.locator("#side .item")).to_contain_text("NodeA session")
    page.reload(wait_until="networkidle")
    expect(node_a).to_have_attribute("aria-pressed", "true")
    expect(page.locator("#side .item")).to_have_count(1)
    node_a.click(button="right")
    expect(page.locator("#session-total")).to_have_text("2")
    expect(page.locator("#side .item")).to_have_count(2)
    expect(node_b).to_have_attribute("aria-pressed", "true")
    expect(node_c).to_have_attribute("aria-pressed", "false")
    assert page.evaluate("JSON.parse(localStorage.getItem('sessiondock.hub./.nodesOff'))") == [NID["c"]]
    node_c.click()
    page.wait_for_function('visible().length === 3')
    # The first press's click-suppression timer must not clear the second press.
    for off in ([NID["b"], NID["c"]], []):
        pointer = {"pointerType": "touch", "pointerId": 40,
                   "button": 0, "clientX": 20, "clientY": 20}
        node_a.dispatch_event("pointerdown", pointer)
        page.wait_for_timeout(700)
        node_a.dispatch_event("pointerup", pointer)
        node_a.dispatch_event("click")
        assert page.evaluate("[...Nodes.off].sort()") == off
    page.get_by_role("button", name="NodeB 1", exact=True).dblclick()
    page.wait_for_function('visible().length === 3')
    expect(node_b).to_have_attribute("title", FILTER_HINT)
    # A compressed header keeps every machine chip inline, showing only its initials
    # (two letters when initials clash) and no count; a click still toggles that machine.
    page.set_viewport_size({"width": 390, "height": 844})
    page.wait_for_function("document.querySelector('header').classList.contains('header-fold-nodes')")
    shown = page.locator("#node-chips button").evaluate_all("""e => e.map(b => [...b.children]
      .filter(c => getComputedStyle(c).display !== 'none').map(c => c.textContent).join(' '))""")
    assert shown == ["No", "No", "V"], shown
    page.get_by_role("button", name="Vega 1", exact=True).click()
    page.wait_for_function('visible().length === 2')
    page.get_by_role("button", name="Vega 1", exact=True).click()
    page.wait_for_function('visible().length === 3')
    page.set_viewport_size({"width": 1280, "height": 900})
    page.wait_for_function("!document.querySelector('header').classList.contains('header-fold-nodes')")

    # Agent Type has the same exclusive gesture. Give the three synthetic rows distinct types
    # locally, then verify both desktop right-click and touch long-press (including the browser's
    # trailing click, which must not undo the exclusive choice).
    page.evaluate("""() => {
      const types = ['claude', 'codex', 'grok'];
      S.sessions.forEach((row, index) => { row.source = types[index]; });
      renderChips(); renderSide();
    }""")
    page.locator('#chips button[data-source="codex"]').click(button="right")
    assert page.evaluate("[...S.off].sort()") == page.evaluate("Object.keys(SOURCES).filter(source => source !== 'codex').sort()")
    grok = page.locator('#chips button[data-source="grok"]')
    grok.dispatch_event("pointerdown", {"pointerType": "touch", "pointerId": 41,
                                        "button": 0, "clientX": 20, "clientY": 20})
    page.wait_for_timeout(550)
    grok.dispatch_event("pointerup", {"pointerType": "touch", "pointerId": 41,
                                      "button": 0, "clientX": 20, "clientY": 20})
    grok.dispatch_event("click")
    assert page.evaluate("[...S.off].sort()") == page.evaluate("Object.keys(SOURCES).filter(source => source !== 'grok').sort()")
    assert page.evaluate("JSON.parse(localStorage.getItem('sessiondock.hub./.off')).sort()") == page.evaluate("Object.keys(SOURCES).filter(source => source !== 'grok').sort()")
    page.evaluate("""() => {
      S.off.clear(); store.set('off', []); loadSessions(true);
    }""")
    page.wait_for_function("S.sessions.length === 3 && S.sessions.every(row => row.source === 'claude')")
    # Search streams NDJSON progress; a slow machine keeps the bar visible.
    check_search_submit(page, screenshot=screenshot)
    for names in (["NodeB"], ["NodeA", "NodeB", "Vega"]):
        seq = page.locator("#stat").get_attribute("data-seq")
        with page.expect_request(lambda r: "/api/search?" in r.url):
            node_b.click(button="right")
        page.wait_for_function("(seq) => document.querySelector('#stat').dataset.seq !== seq", arg=seq)
        assert sorted(r["node_name"] for r in page.evaluate("S.results")) == names
    b.set(search_steps=6, search_delay=0.5)
    seq = page.locator("#stat").get_attribute("data-seq")
    page.locator("#q").press("Enter")
    page.wait_for_function('document.querySelector("#search-progress b")?.textContent.includes(" / ")')
    assert page.locator("#search-progress").is_visible()
    page.wait_for_function("(seq) => document.querySelector('#stat').dataset.seq !== seq", arg=seq, timeout=20000)
    assert page.evaluate("S.results.length") == 3
    b.pop("search_steps", "search_delay")
    b.set(search_error=True)
    seq = page.locator("#stat").get_attribute("data-seq")
    page.locator("#q").press("Enter")
    page.wait_for_function("(seq) => document.querySelector('#stat').dataset.seq !== seq", arg=seq)
    assert page.locator("#node-notice").is_hidden()
    assert page.evaluate('Nodes.list.find(n => n.name === "NodeB").online')
    chip = page.locator(f'#node-chips button[data-node="{NID["b"]}"]')
    page.wait_for_function("""nid => {
      const b = document.querySelector(`#node-chips button[data-node="${nid}"]`);
      return b?.classList.contains('node-issue') && (b.title || '').includes('全文搜索失败');
    }""", arg=NID["b"])
    chip.hover()
    assert "全文搜索失败" in (chip.get_attribute("title") or "")
    b.pop("search_error")
    page.evaluate("cancelSearch(true)")
    page.wait_for_function("""nid => {
      const b = document.querySelector(`#node-chips button[data-node="${nid}"]`);
      return b && !b.classList.contains('node-issue');
    }""", arg=NID["b"])
    check_node_chip_issue(page)
    # Open the same native id on two machines through the proxy: media and SSE.
    for node, char in ((a, "a"), (b, "b")):
        uid = scoped(NID[char], "claude:same-file-hash")
        page.evaluate("(uid) => openSession(uid)", uid)
        page.wait_for_function('(name) => document.querySelector("#msgs")?.textContent.includes("reply " + name)', arg=node.name)
        page.wait_for_function('Array.from(document.querySelectorAll("#msgs img")).some(i => i.complete && i.naturalWidth > 0)')
        node.set(messages=node.state()["messages"] + [{"role": "assistant", "text": node.name + " streamed update", "ts": "2026-09-07T00:01:00Z"}])
        page.wait_for_function('(name) => document.querySelector("#msgs")?.textContent.includes(name + " streamed update")', arg=node.name)
        assert page.evaluate("S.sel") == uid
        assert node.name in page.locator("#detail .dhead").inner_text()
    page.evaluate("closeWatch()")


def check_node_chip_issue(page):
    """Live/term failures gray the machine chip and put the reason in title; #node-notice stays off."""
    result = page.evaluate("""async () => {
      const notice = document.querySelector('#node-notice');
      const nid = Nodes.list.find(n => n.name === 'NodeB').id;
      const chip = document.querySelector(`#node-chips button[data-node="${nid}"]`);
      const fail = {nodes: Nodes.list, errors: [{node_id: nid, name: 'NodeB', error: 'timeout'}]};
      const ok = {nodes: Nodes.list, errors: []};
      applyNodeState(fail, 'live');
      applyNodeState(fail, 'term');
      const shown = {
        noticeHidden: notice.hidden, noticeText: notice.textContent,
        issue: chip.classList.contains('node-issue'), title: chip.title,
      };
      applyNodeState(ok, 'live');
      applyNodeState(ok, 'term');
      const recovered = {noticeHidden: notice.hidden, issue: chip.classList.contains('node-issue')};
      await Promise.resolve();
      return {shown, recovered, title: chip.title};
    }""")
    shown, recovered = result["shown"], result["recovered"]
    assert shown["noticeHidden"] and not shown["noticeText"], shown
    assert shown["issue"], shown
    assert "运行状态" in shown["title"] and "终端列表" in shown["title"], shown
    assert recovered["noticeHidden"], recovered
    assert not recovered["issue"], recovered
    chip = page.locator(f'#node-chips button[data-node="{NID["b"]}"]')
    expect(chip).to_have_attribute("title", FILTER_HINT)
    chip.hover()


def check_nesting(page, injector):
    # This fixture injects a full tree; explicitly request the full-list mode.
    page.locator("#nest-flat").click()
    injector.on = True
    page.evaluate("loadSessions(true)")
    page.wait_for_function("S.sessions.length === 6 && S.sessions.some(s => s.nest_parent)")
    toggle = page.locator("#nest-toggle")
    assert toggle.is_visible()
    toggle.click()
    page.wait_for_function("S.nest === true")
    assert page.evaluate("JSON.parse(localStorage.getItem('sessiondock.hub./.nest'))") is True
    rows = page.evaluate(ROWS_JS)
    children = [r for r in rows if r["uid"] and "child-of-same" in r["uid"]]
    assert len(children) == 3 and all(r["depth"] == 1 for r in children), rows
    roots = [r for r in rows if r["depth"] == 0]
    assert all(r["caret"] for r in roots), rows
    # Each child sits directly under the root of its own machine, never under another machine's
    # session with the same native id.
    for index, row in enumerate(rows):
        if row["depth"] == 1:
            parent = rows[index - 1]
            assert parent["depth"] == 0 and parent["node"] == row["node"], (parent, row)
    page.get_by_role('button', name='按目录聚合', exact=True).click()
    expect(page.locator('#side > .group')).to_have_count(1)
    rows = page.evaluate(ROWS_JS)
    assert len(rows) == 6, rows
    for index, row in enumerate(rows):
        if row['depth'] == 1:
            parent = rows[index - 1]
            assert parent['depth'] == 0 and parent['node'] == row['node'], (parent, row)
    page.locator("#nest-flat").click()
    page.wait_for_function("S.nest === false")
    injector.on = False
    choose_toolbar_option(page, 'view', 'tree')
    page.evaluate("loadSessions(true)")
    page.wait_for_function("S.sessions.length === 3")


def check_settings(page, nodes, hub):
    vega = nodes[2]
    if not page.locator("#settings").is_visible():
        page.locator("#header-more-btn").click()
    page.click("#settings")
    page.click(".settings-tab[data-tab='machines']")
    page.wait_for_selector("#settings-machines:not([hidden])")
    rows = page.locator("#machine-rows .machine-row")
    assert rows.count() == 3
    names = lambda: page.locator("#machine-rows .machine-row input[type='text']").evaluate_all("e => e.map(i => i.value)")  # noqa: E731
    chips = lambda: page.locator("#node-chips button .node-name").all_text_contents()  # noqa: E731
    vega_row = rows.filter(has=page.locator('input[aria-label="Vega 的名称"]'))
    probes = lambda: len([p for p, _ in vega.state()["gets"] if p.startswith("/api/")])  # noqa: E731
    vega_row.locator(".machine-enabled").uncheck()
    page.wait_for_function('!Nodes.list.some(n => n.name === "Vega") && Nodes.machines.some(n => n.name === "Vega" && !n.enabled)')
    page.wait_for_function('!S.sessions.some(s => s.node_name === "Vega")')
    assert page.locator("#node-chips button", has_text="Vega").count() == 0
    assert names() == ["NodeA", "NodeB", "Vega"], names()
    before = probes()
    page.wait_for_timeout(1500)
    assert probes() == before, "an unticked machine is not probed"
    assert page.evaluate('fetch("api/nodes/" + "c".repeat(32) + "/api/live").then(r => r.status)') == 404
    vega_row.locator(".machine-enabled").check()
    page.wait_for_function('Nodes.list.some(n => n.name === "Vega") && Nodes.machines.every(n => n.enabled)')
    page.wait_for_function('Nodes.list.find(n => n.name === "Vega")?.online === true', timeout=20000)
    page.wait_for_function('S.sessions.some(s => s.node_name === "Vega" && !s.stale)', timeout=20000)
    # Drag Vega's grip to the top: chips, dropdown and the registry follow.
    grip = page.locator('[data-machine-grip="' + NID["c"] + '"]')
    top = page.locator("#machine-rows .machine-row").first.bounding_box()
    box = grip.bounding_box()
    page.mouse.move(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
    page.mouse.down()
    page.mouse.move(box["x"] + box["width"] / 2, top["y"] + 4, steps=8)
    assert names() == ["Vega", "NodeA", "NodeB"], names()
    page.mouse.up()
    page.wait_for_function('Nodes.machines[0]?.name === "Vega" && Nodes.list[0]?.name === "Vega"')
    assert chips() == ["Vega", "NodeA", "NodeB"], chips()
    status, listing = hub.json("GET", "/api/nodes")
    assert [n["id"] for n in listing["machines"]] == [NID["c"], NID["a"], NID["b"]], listing
    # Let the drag's async save+reload (which re-renders the rows) settle before
    # the keyboard reorder, so the debounced save reads the keyboard order and
    # not a row list the reload has just rebuilt.
    page.wait_for_function('document.querySelector("#machine-rows .machine-row [data-machine-grip]")?.dataset.machineGrip === "' + NID["c"] + '"')
    page.wait_for_timeout(700)
    grip = page.locator('[data-machine-grip="' + NID["c"] + '"]')
    grip.focus()
    grip.press("ArrowDown")
    grip.press("ArrowDown")
    assert names() == ["NodeA", "NodeB", "Vega"], names()
    page.wait_for_function('Nodes.list[2]?.name === "Vega"', timeout=20000)
    assert chips() == ["NodeA", "NodeB", "Vega"], chips()
    name_input = page.locator('input[aria-label="NodeA 的名称"]')
    name_input.fill("机房 A")
    name_input.press("Enter")
    page.wait_for_function('Nodes.list.some(n => n.name === "机房 A")')
    page.locator("#settings-dialog .modal-actions button").click()
    events = hub.audit_events()
    assert any(e["event"] == "hub.node.order.changed" for e in events), events
    assert any(e["event"] == "hub.node.display.changed" and e["data"]["to"]["name"] == "机房 A" for e in events), events


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", default=str(REPO / "target/release/sessiondock"))
    parser.add_argument("--hub-binary", default=None)
    parser.add_argument("--screenshot", default=None, help="write a desktop screenshot here")
    args = parser.parse_args()
    hub_binary = Path(args.hub_binary) if args.hub_binary else Path(args.binary).resolve().parent / "sessiondock-hub"
    nodes = [FakeNode(NID["a"], "NodeA"), FakeNode(NID["b"], "NodeB"), FakeNode(NID["c"], "Vega")]
    try:
        with tempfile.TemporaryDirectory(prefix="sessiondock-hub-browser-") as temp:
            hub = Hub(hub_binary, Path(temp), nodes)
            seed_search_moves(hub.root)
            # Exercise the Hub's default web/ path unless testing a separate artifact.
            if Path(hub.env["SESSIONDOCK_WEB_DIR"]).resolve() == (REPO / "web").resolve():
                hub.env.pop("SESSIONDOCK_WEB_DIR")
            hub.start()
            try:
                with sync_playwright() as playwright:
                    launch = {"headless": True}
                    executable = os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE") or (str(CHROMIUM) if CHROMIUM.is_file() else "")
                    if executable:
                        launch["executable_path"] = executable
                    browser = playwright.chromium.launch(**launch)
                    check_tree_capabilities(browser, hub, nodes, args.screenshot)
                    check_live_during_node_restart(browser, hub, nodes, args.screenshot)
                    check_linked_reload(browser, hub, nodes, args.screenshot)
                    check_moved_search(browser, hub, nodes[0])
                    check_directory_view(browser, hub, args.screenshot)
                    check_trash_order(browser, hub, nodes)
                    mobile = browser.new_context(viewport={"width": 675, "height": 515},
                                                 has_touch=True, is_mobile=True,
                                                 color_scheme="dark", service_workers="block")
                    try:
                        page = mobile.new_page()
                        page.goto(f"http://127.0.0.1:{hub.port}/", wait_until="domcontentloaded")
                        expect(page.locator("#side .item[data-uid]")).to_have_count(3)
                        shot = Path(args.screenshot) if args.screenshot else None
                        check_search_submit(page, touch=True,
                                            screenshot=shot.with_stem(shot.stem + "-mobile") if shot else None)
                    finally:
                        mobile.close()
                    context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
                    injector = Injector()
                    context.route("**/api/sessions*", injector.handle)
                    page = context.new_page()
                    errors = []
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    # Page errors matter. A console 404 here is only the test's own
                    # `fetch` probe that an unticked machine returns 404 (an expected
                    # response, logged by Chromium as a resource error), not a page fault.
                    page.on("console", lambda message: errors.append(message.text)
                            if message.type == "error" and "404" not in message.text else None)
                    response = page.goto(f"http://127.0.0.1:{hub.port}/", wait_until="networkidle")
                    assert response.status == 200
                    check_page(page, nodes, hub, args.screenshot)
                    check_nesting(page, injector)
                    check_settings(page, nodes, hub)
                    if args.screenshot:
                        page.screenshot(path=args.screenshot)
                    assert not errors, errors
                    browser.close()
            finally:
                hub.stop()
    finally:
        for node in nodes:
            node.stop()
    print("PASS hub_browser: hub page over three fake nodes (filter, nesting, NDJSON search, chip issue tip, proxy session, settings)")


if __name__ == "__main__":
    main()
