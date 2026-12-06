#!/usr/bin/env python3
"""Copy session identities through real Chromium menus and clipboard; private fixtures only."""

import argparse
import os
from pathlib import Path
import tempfile

from playwright.sync_api import expect, sync_playwright
from history_fixtures import BINARY, build_corpus, isolated_server
from hub_fixtures import FakeNode, Hub, scoped


def open_row_menu(page, uid, selector, touch=False):
    row = page.locator(f'#side .item[data-uid="{uid}"]')
    row.scroll_into_view_if_needed()
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    if touch:
        box = row.bounding_box()
        cdp = page.context.new_cdp_session(page)
        cdp.send("Input.dispatchTouchEvent", {"type": "touchStart",
                 "touchPoints": [{"x": box["x"] + 40, "y": box["y"] + 20}]})
        try:
            expect(page.locator(selector)).to_be_visible()
        finally:
            cdp.send("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
            cdp.detach()
    else:
        row.click(button="right")
    menu = page.locator(selector)
    expect(menu).to_be_visible()
    box = menu.bounding_box()
    viewport = page.viewport_size
    assert box['x'] >= 0 and box['y'] >= 0
    assert box['x'] + box['width'] <= viewport['width'] and box['y'] + box['height'] <= viewport['height']
    return menu


def menu(page, uid, touch=False):
    open_row_menu(page, uid, "#item-menu", touch)
    assert page.locator('#item-menu').evaluate("el => Array.from(el.children, child => child.dataset.act || child.getAttribute('role'))") == [
        'start-sdk', 'start-cli', 'copy-identity', 'pick', 'separator', 'group', 'attach', 'detach',
        'hide', 'separator', 'stop-tree', 'clone', 'delete-tree', 'delete',
    ], "session actions must stay grouped in the same order, including unavailable actions"
    return page.locator("#item-menu").get_by_role("menuitem", name="复制会话标识", exact=True)


def copy(page, uid, expected, touch=False, notice=""):
    selected = page.evaluate("S.sel")
    menu(page, uid, touch).click()
    expect(page.locator("#item-menu")).to_be_hidden()
    assert page.evaluate("navigator.clipboard.readText()") == expected
    if notice:
        expect(page.locator("#session-link-notice")).to_have_text(notice)
    else:
        expect(page.locator("#session-link-notice")).to_be_hidden()
    assert page.evaluate("S.sel") == selected, "copy must not open another session"


def pick(page, uid, touch=False):
    menu(page, uid, touch)
    page.get_by_role("menuitem", name="多选…", exact=True).click()
    expect(page.locator("#side-tools button")).to_have_text(["全选", "取消"])


def pick_menu(page, uid, touch=False):
    menu = open_row_menu(page, uid, "#pick-menu", touch)
    expect(page.locator("#item-menu")).to_be_hidden()
    return menu.get_by_role("menuitem", name="复制会话标识", exact=True)


def toggle_pick(page, uid):
    page.locator(f'#side .item[data-uid="{uid}"]').click()


def assert_clipboard(page, expected):
    page.wait_for_function("text => navigator.clipboard.readText().then(value => value === text)", arg=expected)


def context_for(browser, base, width=1280, theme="light"):
    context = browser.new_context(viewport={"width": width, "height": 900},
                                  permissions=["clipboard-read", "clipboard-write"], color_scheme=theme,
                                  has_touch=width == 390)
    context.route("**/*", lambda route: route.continue_()
                  if route.request.url.startswith(base + "/") else route.abort())
    page = context.new_page()
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.goto(base, wait_until="networkidle")
    page.wait_for_function("S.sessions.length > 0 && serverHostname")
    return context, page, errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="session-identity-") as temporary, sync_playwright() as pw:
        root = Path(temporary)
        corpus = build_corpus(root / "corpus")
        launch = {"headless": True}
        if os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
            launch["executable_path"] = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE"]
        browser = pw.chromium.launch(**launch)
        with isolated_server(corpus, args.binary, extra_env={"SESSIONDOCK_HOSTNAME": "FixtureLocal"}) as (base, _):
            for width in (1280, 390):
                touch = width == 390
                context, page, errors = context_for(browser, base, width, "dark" if touch else "light")
                identities = {}
                for sid in ("claude-compact", "codex-parent"):
                    print(f"Copy {sid}, width={width}", flush=True)
                    uid = corpus.uid(sid)
                    row = page.evaluate("uid => S.sessions.find(s => s.uid === uid)", uid)
                    expected = f"机器：FixtureLocal\n目录：{row['cwd']}\nagent：{row['source']}\nUUID：{sid}"
                    identities[uid] = expected
                    copy(page, uid, expected, touch)
                first, second = identities
                selected = page.evaluate("S.sel")
                pick(page, first, touch)
                toggle_pick(page, second)
                expect(page.locator("#side-picked")).to_have_text("已选 2 项")
                ordered = page.evaluate("uids => sidebarSessions().filter(row => uids.includes(row.uid)).map(row => row.uid)", list(identities))
                bulk = pick_menu(page, second, touch)
                expect(page.locator("#side-picked")).to_have_text("已选 2 项")
                expect(page.locator("#side-pick-group")).to_be_hidden()
                expect(page.locator("#side-pick-attach")).to_be_hidden()
                if args.screenshots:
                    page.screenshot(path=args.screenshots / f"node-{width}.png")
                    page.locator("#pick-menu").screenshot(path=args.screenshots / f"node-menu-{width}.png")
                page.keyboard.press("Escape")
                expect(page.locator("#pick-menu")).to_be_hidden()
                expect(page.locator("#side-picked")).to_have_text("已选 2 项")
                pick_menu(page, second, touch).click()
                assert_clipboard(page, "\n\n".join(identities[uid] for uid in ordered))
                expect(page.locator("#side-picked")).to_have_text("已选 2 项")
                assert page.evaluate("S.sel") == selected
                expect(page.locator("#session-link-notice")).to_be_hidden()
                page.locator("#side-pick-cancel").click()
                # Denied Clipboard API falls back to the browser's actual copy command.
                page.evaluate("() => { navigator.clipboard.writeText = async () => { throw new Error('denied'); }; }")
                copy(page, uid, expected, width == 390)
                # Copying must also leave an existing inline link notice untouched.
                page.evaluate("showSessionLinkNotice('已有会话链接说明')")
                if width == 390: page.locator('.mobile-back').click()
                copy(page, uid, expected, width == 390, notice="已有会话链接说明")
                page.evaluate("showSessionLinkNotice('')")
                # If both browser paths fail, report the failure visibly.
                page.evaluate("() => { document.execCommand = () => false; }")
                menu(page, uid, width == 390).click()
                expect(page.locator("dialog.app-popup")).to_contain_text("复制会话标识失败")
                page.get_by_role("button", name="知道了", exact=True).click()
                # Rows without a native ID must not copy a UID or launch name as a UUID.
                page.evaluate("uid => { S.sessions.find(s => s.uid === uid).sid = ''; }", uid)
                expect(menu(page, uid, width == 390)).to_have_attribute("aria-disabled", "true")
                page.get_by_role("menuitem", name="多选…", exact=True).click()
                pick_menu(page, uid, touch)
                expect(bulk).to_be_disabled()
                toggle_pick(page, first)
                pick_menu(page, first, touch)
                expect(bulk).to_be_enabled()
                bulk.click()
                expect(page.locator("dialog.app-popup")).to_contain_text("复制会话标识失败")
                page.get_by_role("button", name="知道了", exact=True).click()
                page.evaluate("delete document.execCommand")
                pick_menu(page, first, touch).click()
                assert_clipboard(page, identities[first])
                expect(page.locator("#side-picked")).to_have_text("已选 2 项")
                page.locator("#side-pick-all").click()
                page.locator("#side-pick-all").click()
                pick_menu(page, first, touch)
                expect(page.locator("#side-picked")).to_have_text("点会话行勾选")
                expect(bulk).to_be_disabled()
                assert not errors, errors
                context.close()
                print(f"PASS local identity: single and multi-select, clipboard fallback/failure, mixed and empty selection; width={width}", flush=True)

        nodes = [FakeNode("a" * 32, "FixtureA"), FakeNode("b" * 32, "FixtureB")]
        hub = None
        try:
            for node, source in zip(nodes, ("grok", "opencode")):
                row = node.state()["row"]
                node.set(row={**row, "source": source, "uid": f"{source}:same-file-hash",
                              "cwd": "/synthetic/中文 project"})
            hub_root = root / "hub"
            hub_root.mkdir()
            hub = Hub(args.binary.resolve().with_name("sessiondock-hub"), hub_root, nodes)
            hub.start()
            base = f"http://127.0.0.1:{hub.port}"
            for width, theme in ((1280, "light"), (390, "dark")):
                touch = width == 390
                context, page, errors = context_for(browser, base, width, theme)
                page.wait_for_function("S.sessions.length === 2")
                identities = {}
                for node, source in zip(nodes, ("grok", "opencode")):
                    uid = scoped(node.nid, f"{source}:same-file-hash")
                    identities[uid] = f"机器：{node.name}\n目录：/synthetic/中文 project\nagent：{source}\nUUID：same-native-id"
                    copy(page, uid, identities[uid], touch)
                first = next(iter(identities))
                pick(page, first, touch)
                page.locator("#side-pick-all").click()
                expect(page.locator("#side-picked")).to_have_text("已选 2 项")
                bulk = pick_menu(page, first, touch)
                if args.screenshots:
                    page.screenshot(path=args.screenshots / f"hub-{width}.png")
                    page.locator("#pick-menu").screenshot(path=args.screenshots / f"hub-menu-{width}.png")
                bulk.click()
                ordered = page.evaluate("sidebarSessions().map(row => row.uid)")
                assert_clipboard(page, "\n\n".join(identities[uid] for uid in ordered))
                pick_menu(page, first, touch)
                group = page.locator("#side-pick-group")
                group.press("ArrowRight")
                expect(page.locator("#session-group-menu")).to_be_visible()
                if args.screenshots:
                    page.screenshot(path=args.screenshots / f"hub-group-{width}.png")
                page.keyboard.press("Escape")
                expect(group).to_be_focused()
                page.locator("#side-pick-attach").click()
                expect(page.locator("#side-picked")).to_contain_text("点击要附属的会话")
                expect(bulk).to_be_hidden()
                assert not errors, errors
                context.close()
                print(f"PASS Hub identity: two machines with the same native SID; width={width}", flush=True)
        finally:
            if hub:
                hub.stop()
            for node in nodes:
                node.stop()
            browser.close()


if __name__ == "__main__":
    main()
