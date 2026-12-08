#!/usr/bin/env python3
"""Synthetic-only legacy Chromium search acceptance; no native homes or CLIs.

Build the server first, then run this script with Python Playwright/Chromium.
Every session is generated in a temporary directory and the server is bound to
an isolated loopback port. Tests drive the existing search box and flag buttons.
"""

import argparse
import json
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace


from input_hit_fixtures import hit_fill

from playwright.sync_api import expect, sync_playwright

from history_fixtures import BINARY, Corpus, claude_row, codex_message, codex_row, isolated_server
from hub_fixtures import Hub
from node_auth_fixtures import TOKEN, free_port, node_env


def corpus(root):
    data = Corpus(root)
    for source in ("claude", "codex", "grok"):
        (root / source).mkdir(parents=True)
    rows = [claude_row("search-main", "user", "u0", None, "Synthetic search title"),
            claude_row("search-main", "assistant", "a0", "u0", "Needle Cat cat caterpillar cat. 猫 猫猫 a.b A.B 无法识别的tag？ xtag"),
            claude_row("search-main", "assistant", "context-a", "a0",
                       "这是用于浏览器验收的临时合成上下文，前面的文字足够长，真正的分组关键词在摘要后面。"
                       "这是第二段临时合成上下文，前面出现接点两个字，但只有后面的测试才是本次搜索的关键词。"),
            claude_row("search-main", "user", "old-u", "a0", "DISCARDED_SEARCH_ONLY"),
            claude_row("search-main", "assistant", "old-a", "old-u", "DISCARDED_SEARCH_ANSWER"),
            {"type": "last-prompt", "leafUuid": "context-a"}]
    data.put("search-main", "claude", rows, [])
    data.put("search-broken", "claude", [
        claude_row("search-broken", "user", "u0", None, "Unsupported synthetic history"),
        # Scalar content is unreadable (unknown kinds are skipped).
        {"type": "user", "message": {"role": "user", "content": 42}}], [])
    data.put("codex-search", "codex", [
        codex_row("session_meta", {"id": "codex-search", "cwd": "/synthetic/search"}),
        codex_message("user", "Codex browser fixture"),
        codex_message("assistant", "Needle from another provider")], [])
    return data


def search_result_location(browser, base, width, theme, screenshots, surface):
    context = browser.new_context(viewport={'width': width, 'height': 900},
                                  color_scheme=theme, service_workers='block')
    try:
        page = context.new_page()
        errors, pages = [], []
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.on('request', lambda request: pages.append(request.url)
                if '/page?cursor=' in request.url else None)
        page.goto(base, wait_until='domcontentloaded')
        query = page.locator('#q')
        page.locator('#opts button[data-o="regex"]').click()
        query.fill('ArchiveNe[e]dle')
        query.press('Enter')
        result = page.locator('#side .item').filter(has_text='Search location fixture')
        expect(result.locator('.snip mark')).to_have_text('ArchiveNeedle')
        result.locator('.t').click()
        mark = page.locator('#msgs mark.cur')
        expect(mark).to_have_text('ArchiveNeedle')
        bubble = mark.locator('xpath=ancestor::div[contains(@class,"message-bubble")]').first
        expect(bubble).to_contain_text('旧记录 0111')
        expect(mark).to_be_in_viewport()
        expect(page.locator('#msgs .history-gap')).to_have_count(1)
        expect(page.locator('#mcount')).to_have_text('1/2 处匹配')
        assert len(pages) == 3, pages
        if screenshots:
            page.screenshot(path=str(screenshots / f'{surface}-{width}-{theme}-history.png'))
            bubble.screenshot(path=str(screenshots / f'{surface}-{width}-{theme}-match.png'))

        if width < 600:
            page.locator('#detail .mobile-back').click()
        # Re-select the same result after its matching page is in the cache.
        result.locator('.t').press('Enter')
        expect(mark).to_have_text('ArchiveNeedle')
        expect(mark).to_be_in_viewport()
        assert len(pages) == 3, pages
        if width >= 600:
            # A cold tab has an independent history cache. Hold its first
            # pagination request while leaving fulltext search.
            cold = context.new_page()
            cold.goto(base, wait_until='domcontentloaded')
            cold.locator('#q').fill('ArchiveNe[e]dle')
            cold.locator('#q').press('Enter')
            held = []
            cold.route('**/page?cursor=*', lambda route: held.append(route))
            cold_result = cold.locator('#side .item').filter(has_text='Search location fixture')
            with cold.expect_request(lambda request: '/page?cursor=' in request.url):
                cold_result.locator('.t').click()
            gap = cold.locator('#msgs .history-gap-load')
            expect(gap).to_contain_text('正在定位匹配')
            with cold.expect_event('requestfailed', lambda request: '/page?cursor=' in request.url):
                cold.locator('#side-search-exit').click()
            held[0].abort()
            cold.unroute_all(behavior='wait')
            expect(gap).to_contain_text('载入全部')
            expect(cold.locator('#msgs mark')).to_have_count(0)
            cold.close()
        assert not errors, errors
        print(f'PASS {surface} {width}/{theme}: search lands on older duplicate across three pages, then cached result',
              flush=True)
    finally:
        context.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="sessiondock-search-browser-") as directory:
        data = corpus(Path(directory))
        port = free_port()
        extra = {**node_env(data.root, port, '127.0.0.0/8'), 'SESSIONDOCK_HISTORY_PAGE_EVENTS': '40'}
        with isolated_server(data, args.binary, extra_env=extra) as (base, _opener), sync_playwright() as playwright:
            launch = {"headless": True}
            if os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
                launch["executable_path"] = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE"]
            browser = playwright.chromium.launch(**launch)
            try:
                context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
                context.route("**/*", lambda route: route.continue_()
                              if route.request.url.startswith(base + "/") else route.abort())
                page = context.new_page()
                errors, requests, searches = [], [], []
                page.on("pageerror", lambda error: errors.append(str(error)))
                page.on("request", lambda request: requests.append(request.url))
                page.on("response", lambda response: searches.append((response.url, response.status,
                    response.headers.get("content-type", ""))) if "/api/search?" in response.url else None)
                page.goto(base, wait_until="networkidle")
                assert page.evaluate("SessionDockCapabilities.allows('search')") is True
                expect(page.locator("#backend-notice")).to_be_hidden()  # no standing banner
                expect(page.locator('#side-search-state')).to_be_hidden()
                normal_background = page.locator('#side').evaluate('el => getComputedStyle(el).backgroundColor')

                def single_row():
                    layout = page.evaluate("""() => {
                        const box = document.querySelector('.qbox').getBoundingClientRect();
                        return {left: box.left, right: box.right,
                            controls: [...document.querySelectorAll('.qbox input, .qbox button')]
                                .map(el => { const r = el.getBoundingClientRect();
                                    return {left: r.left, right: r.right, center: r.top + r.height / 2}; })};
                    }""")
                    centers = [control["center"] for control in layout["controls"]]
                    assert len(centers) == 5 and max(centers) - min(centers) < 1, layout
                    assert all(control["left"] >= layout["left"] and control["right"] <= layout["right"]
                               for control in layout["controls"]), layout

                single_row()
                expect(page.locator('#search-mode-toggle')).to_have_text("AND")
                expect(page.locator('#search-mode-toggle')).to_have_class("on")
                original_width = page.locator('#left').evaluate("el => el.style.width")
                page.locator('#left').evaluate("el => el.style.width = '200px'")
                single_row()
                page.locator('#left').evaluate("(el, width) => el.style.width = width", original_width)
                page.locator(f'#side .item[data-uid="{data.uid("search-main")}"]').click()
                expect(page.locator("#msgs")).to_contain_text("Needle Cat cat")

                def wait_search(old):
                    page.wait_for_function("old => String(document.querySelector('#stat').dataset.seq || '') !== old", arg=old)
                    expect(page.locator("#search-progress")).not_to_be_visible()

                def search(query):
                    old = page.locator("#stat").get_attribute("data-seq") or ""
                    hit_fill(page.locator("#q"), query)
                    page.locator("#q").press("Enter")
                    wait_search(old)

                def flag(name):
                    old = page.locator("#stat").get_attribute("data-seq") or ""
                    page.locator(f'#opts button[data-o="{name}"]').click()
                    wait_search(old)

                def mode(name):
                    old = page.locator("#stat").get_attribute("data-seq") or ""
                    toggle = page.locator('#search-mode-toggle')
                    assert toggle.inner_text() != ("OR" if name == "any" else "AND")
                    toggle.click()
                    wait_search(old)

                def hits(expected):
                    # Read the actual rendered result row, not a private state
                    # override; the highlighted snippet and hit badge coexist.
                    item = page.locator(f'#side .item[data-uid="{data.uid("search-main")}"]')
                    expect(item).to_be_visible()
                    expect(item.locator(".m")).to_contain_text(f"命中 {expected}")

                # The server supplies 40 characters before the hit. At the
                # minimum sidebar width that used to put the actual keyword
                # below the two visible snippet lines (BUG-20261001-075448).
                page.locator('#left').evaluate("el => el.style.width = '200px'")
                snippet = page.locator(f'#side .item[data-uid="{data.uid("search-main")}"] .snip')

                def visible_snippet_hit(query):
                    expect(snippet.locator('mark')).to_have_text(query)
                    geometry = snippet.evaluate('''el => {
                        const box = el.getBoundingClientRect(), hit = el.querySelector('mark').getBoundingClientRect();
                        const style = getComputedStyle(el.querySelector('mark'));
                        return {top: box.top, bottom: box.bottom, hitTop: hit.top, hitBottom: hit.bottom,
                            background: style.backgroundColor, decoration: style.textDecorationLine};
                    }''')
                    assert geometry['hitTop'] >= geometry['top'] and geometry['hitBottom'] <= geometry['bottom'], geometry
                    assert geometry['background'] == 'rgb(255, 224, 138)' and geometry['decoration'] == 'none', geometry
                    assert query in snippet.get_attribute('title')

                for query in ('分组', '测试'):
                    search(query)
                    visible_snippet_hit(query)
                    flag('case')  # Reuses the existing row through patchSidebarRow.
                    visible_snippet_hit(query)
                    flag('case')
                    flag('regex')
                    visible_snippet_hit(query)
                    flag('regex')
                page.locator('#left').evaluate("(el, width) => el.style.width = width", original_width)

                search("needle")
                expect(page.locator('#side-search-state')).to_be_visible()
                expect(page.locator('#side-search-query')).to_have_text('needle')
                expect(page.locator('#side-search-count')).to_have_text('2 条')
                assert page.locator('#side').evaluate('el => getComputedStyle(el).backgroundColor') != normal_background
                expect(page.locator("#side .item[data-uid]")).to_have_count(2)
                expect(page.locator("#stat")).to_contain_text("结果不完整")
                expect(page.locator("#stat")).to_contain_text("Unsupported synthetic history")
                expect(page.locator("#msgs")).to_contain_text("Needle Cat cat")
                page.locator(f'#side .item[data-uid="{data.uid("codex-search")}"]').click()
                expect(page.locator("#msgs")).to_contain_text("Needle from another provider")
                expect(page.locator("#a-term")).to_be_visible()
                expect(page.locator("#a-term")).to_have_attribute("aria-disabled", "true")

                # Session-level AND spans messages; both terms are highlighted.
                search("Needle Synthetic")
                expect(page.locator("#side .item[data-uid]")).to_have_count(1)
                main = page.locator(f'#side .item[data-uid="{data.uid("search-main")}"]')
                expect(main.locator(".snip")).to_contain_text("Needle")
                expect(main.locator(".snip")).to_contain_text("Synthetic")
                main.click()
                expect(page.locator("#msgs mark").filter(has_text="Needle")).to_have_count(1)
                expect(page.locator("#msgs mark").filter(has_text="Synthetic")).to_have_count(1)
                mode("any")
                expect(page.locator("#side .item[data-uid]")).to_have_count(2)
                assert "mode=any" in searches[-1][0]
                page.reload(wait_until="networkidle")
                expect(page.locator('#search-mode-toggle')).to_have_text("OR")
                expect(page.locator('#search-mode-toggle')).to_have_class("on")
                search("Needle Synthetic")
                expect(page.locator("#side .item[data-uid]")).to_have_count(2)
                mode("all")
                search('"Needle Cat" Synthetic')
                expect(page.locator("#side .item[data-uid]")).to_have_count(1)
                search('"Needle Synthetic"')
                expect(page.locator("#side .item[data-uid]")).to_have_count(0)

                search("tag")
                hits(2)
                flag("word")
                hits(1)
                main = page.locator(f'#side .item[data-uid="{data.uid("search-main")}"]')
                expect(main.locator(".snip")).to_contain_text("无法识别的tag")
                main.click()
                expect(page.locator("#msgs mark")).to_have_count(1)
                expect(page.locator("#msgs mark")).to_have_text("tag")
                assert page.evaluate("""() => {
                    const mark = document.querySelector('#msgs mark');
                    return mark.previousSibling.textContent.endsWith('的');
                }""")
                flag("word")

                search("cat")
                hits(4)
                flag("word")
                hits(3)
                flag("case")
                hits(2)
                search("c.t")
                expect(page.locator("#side .item[data-uid]")).to_have_count(0)
                flag("regex")
                expect(page.locator("#search-mode-toggle")).to_be_disabled()
                expect(page.locator("#search-mode-toggle")).to_have_class("on")
                single_row()
                hits(2)
                assert any("word=1" in url and "case=1" in url and "regex=1" in url for url, _, _ in searches)
                page.locator(f'#side .item[data-uid="{data.uid("search-main")}"]').click()
                expect(page.locator("#msgs")).to_contain_text("Needle Cat cat")
                expect(page.locator("#msgs")).not_to_contain_text("DISCARDED_SEARCH_ONLY")

                # Lookahead is accepted by the server.
                search("(?=cat)")
                expect(page.locator("#stat")).to_contain_text("全文命中")
                expect(page.locator("#stat")).not_to_have_class("err")
                assert searches[-1][1] == 200
                expect(page.locator("#a-term")).to_be_visible()
                search("cat")
                hits(2)
                expect(page.locator("#stat")).not_to_have_class("err")

                # Proxy-buffered NDJSON must not rebuild the entire sidebar
                # for every match record (BUG-20260927-070141-5ebf14).
                result = page.request.get(base + "/api/search?q=Needle").json()
                burst = [
                    {"type": "matches", "results": result["results"]},
                    {"type": "progress", "done": 1, "total": 2},
                ] * 1000
                payload = "\n".join(json.dumps(event) for event in [
                    *burst, {"type": "result", "data": result},
                ]) + "\n"
                page.route("**/api/search?**", lambda route: route.fulfill(
                    status=200, content_type="application/x-ndjson", body=payload))
                page.evaluate(r"""() => {
                    window.searchPaints = 0;
                    // Each streamed result render updates the visible status.
                    // Count records, even if one callback batches many updates.
                    window.searchPaintObserver = new MutationObserver(records => {
                        window.searchPaints += records.length;
                    });
                    window.searchPaintObserver.observe(document.querySelector('#stat'), {childList:true});
                }""")
                search("Needle")
                expect(page.locator("#side .item[data-uid]")).to_have_count(2)
                paints = page.evaluate("window.searchPaints")
                page.evaluate("window.searchPaintObserver.disconnect()")
                assert 1 <= paints < 20, paints
                page.unroute("**/api/search?**")

                # Keep a synthetic stream open while the user hits Backspace.
                # Its late result must not restore the canceled search.
                page.evaluate(r"""result => {
                    const original = window.fetch;
                    window.fetch = (url, opts) => {
                        if (!String(url).includes('api/search?')) return original(url, opts);
                        const encoder = new TextEncoder();
                        window.lateSearchResult = null;
                        return Promise.resolve(new Response(new ReadableStream({
                            start(controller) {
                                controller.enqueue(encoder.encode(JSON.stringify({
                                    type: 'matches', results: result.results
                                }) + '\n'));
                                window.lateSearchResult = () => {
                                    controller.enqueue(encoder.encode(JSON.stringify({
                                        type: 'result', data: result
                                    }) + '\n'));
                                    controller.close();
                                };
                            }
                        }), {headers: {'Content-Type': 'application/x-ndjson'}}));
                    };
                    window.restoreSearchFetch = () => { window.fetch = original; };
                }""", result)
                hit_fill(page.locator("#q"), "Needle")
                page.locator("#q").press("Enter")
                expect(page.locator("#side-search-count")).to_have_text("2 条")
                page.locator("#q").press("Backspace")
                expect(page.locator("#q")).to_have_value("Needl")
                expect(page.locator("#search-progress")).not_to_be_visible()
                expect(page.locator("#side-search-label")).to_have_text("筛选结果")
                page.evaluate("window.lateSearchResult(); window.restoreSearchFetch()")
                page.wait_for_timeout(100)
                expect(page.locator("#side-search-label")).to_have_text("筛选结果")
                expect(page.locator("#side .item[data-uid]")).to_have_count(0)
                print(f"PASS buffered search: 2000 NDJSON records, {paints} status updates; Backspace cancels late results")

                # Reloading the page clears the search;
                # the next search still uses the independently namespaced flags.
                page.reload(wait_until="networkidle")
                expect(page.locator("#q")).to_have_value("")
                expect(page.locator("#side .item[data-uid]")).to_have_count(3)
                expect(page.locator('#side-search-state')).to_be_hidden()
                # The search mode remains obvious inside the list area at both
                # widths; its heading stays put when the session list scrolls.
                for index in range(40):
                    sid = f'search-scroll-{index}'
                    data.put(sid, 'codex', [codex_row('session_meta', {'id': sid, 'cwd': '/synthetic/search'}),
                        codex_message('user', f'Needle scroll fixture {index}')], [])
                for width in (1280, 390):
                    page.set_viewport_size({'width': width, 'height': 700})
                    page.reload(wait_until='networkidle')
                    if width < 600:
                        # Restoring the selected session is asynchronous after
                        # reload. Wait for its actual back button before
                        # returning to the list; an immediate visibility probe
                        # can race the restored mobile detail view.
                        back = page.locator('#detail .mobile-back')
                        expect(back).to_be_visible()
                        back.click()
                    expect(page.locator('#q')).to_be_visible()
                    search('Needle')
                    banner = page.locator('#side-search-state')
                    expect(banner).to_be_visible()
                    before = banner.bounding_box()
                    assert before['height'] <= 32, before
                    side = page.locator('#side')
                    bounds = side.bounding_box()
                    page.mouse.move(bounds['x'] + bounds['width']/2, bounds['y'] + bounds['height']/2)
                    for _ in range(40):
                        metrics = side.evaluate('e => ({top:e.scrollTop, max:e.scrollHeight-e.clientHeight})')
                        if metrics['max'] > 0 and metrics['max'] - metrics['top'] <= 2:
                            break
                        page.mouse.wheel(0, 700)
                        page.wait_for_timeout(50)
                    assert metrics['top'] > 0 and metrics['max'] - metrics['top'] <= 2, metrics
                    for _ in range(40):
                        page.mouse.wheel(0, -700)
                        page.wait_for_timeout(50)
                        if side.evaluate('e => e.scrollTop') <= 1:
                            break
                    assert side.evaluate('e => e.scrollTop') <= 1
                    assert banner.bounding_box()['y'] == before['y']
                    expect(page.locator('#side-search-exit')).to_be_in_viewport()
                    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
                    page.locator('#side-search-exit').click()
                    expect(banner).to_be_hidden()
                    expect(page.locator('#side .item[data-uid]')).to_have_count(43)
                    assert page.locator('#side').evaluate('el => getComputedStyle(el).backgroundColor') == normal_background
                    hit_fill(page.locator('#q'), '很长的搜索条件' * 20)
                    expect(banner).to_be_visible()
                    assert banner.bounding_box()['height'] <= 32
                    expect(page.locator('#side-search-exit')).to_be_in_viewport()
                    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
                    search('no-such-session')
                    expect(page.locator('#side')).to_contain_text('当前搜索无匹配会话')
                    page.get_by_role('button', name='返回全部会话', exact=True).click()
                    expect(banner).to_be_hidden()
                    expect(page.locator('#q')).to_have_value('')
                    expect(page.locator('#side .item[data-uid]')).to_have_count(43)
                assert not errors, errors
                assert all(url.startswith(base + "/") for url in requests)
                assert any(status == 200 and "application/x-ndjson" in mime for _, status, mime in searches)
                assert all("progress=1" in url for url, _, _ in searches)
                print("PASS legacy search browser: AND/OR across messages, phrases, per-term highlighting, stored mode, inline regex, NDJSON results/progress and flags")
                context.close()
                sid = 'search-location'
                data.put(sid, 'codex', [
                    codex_row('session_meta', {'id': sid, 'cwd': '/synthetic/search'}),
                    codex_message('user', 'Search location fixture'),
                    *[codex_message('user', f'旧记录 {index:04d}。' + (' ArchiveNeedle 已确认。'
                      if index in (111, 576) else ' 页面操作与后续结果保持一致。')) for index in range(580)],
                ], [])
                hub_root = data.root / 'hub'
                hub_root.mkdir()
                hub = Hub(args.binary.resolve().with_name('sessiondock-hub'), hub_root,
                          [SimpleNamespace(name='SearchNode', token=TOKEN, port=port)])
                try:
                    hub.start()
                    for surface, endpoint in (('node', base), ('hub', f'http://127.0.0.1:{hub.port}')):
                        for width, theme in ((1280, 'light'), (390, 'dark')):
                            search_result_location(browser, endpoint, width, theme, args.screenshots, surface)
                finally:
                    hub.stop()
            finally:
                browser.close()


if __name__ == "__main__":
    main()
