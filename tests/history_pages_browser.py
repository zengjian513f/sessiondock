#!/usr/bin/env python3
"""Real bounded Rust history pages, SSE races and explicit recovery in Chromium.

Only owned synthetic native records are appended/rewritten. Network deferrals
retain real server responses; injected 404/409/410 cases test recovery controls.
No predecessor service, native home, CLI or paid call is used.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import tempfile
from datetime import datetime, timezone
from urllib.parse import urlsplit, parse_qs


from browser_race_assets import install_small_render_batches
from playwright.sync_api import expect, sync_playwright
from history_fixtures import BINARY, Corpus, claude_row, codex_row, encoded, get_json, isolated_server
from media_browser import PNG, image, native_bytes, uid


def row(text, picture=False):
    content = [{"type":"input_text","text":text}]
    if picture:
        content.append(image("codex",PNG))
    return codex_row("response_item",{"type":"message","role":"user","content":content})


def build(root):
    corpus = Corpus(root)
    for source in ("claude","codex","grok"):
        (root/source).mkdir()
    corpus.put("codex-pages","codex",[codex_row("session_meta",{"id":"codex-pages","cwd":"/synthetic/pages"}),
        *[row(f"PAGE ROW {index:04d}",index==150) for index in range(1400)]],[])
    corpus.put("codex-other","codex",[codex_row("session_meta",{"id":"codex-other","cwd":"/synthetic/other"}),row("OTHER VIEW ONLY")],[])
    corpus.put("codex-page-agent","codex",[codex_row("session_meta",{"id":"codex-page-agent","session_id":"codex-pages",
        "thread_source":"subagent","parent_thread_id":"codex-pages","forked_from_id":"codex-pages","cwd":"/synthetic/pages"}),
        *[row(f"AGENT ROW {index:04d}") for index in range(750)]],[])
    activity_rows=[codex_row("session_meta",{"id":"codex-page-activity","cwd":"/synthetic/activity"}),
        *[row(f"ACTIVITY ROW {index:04d}") for index in range(1100)]]
    activity_rows[-1]["payload"]["turn_id"]="activity-turn"
    activity_rows.append(codex_row("response_item",{"type":"function_call","name":"shell_command",
        "call_id":"synthetic-activity-call","turn_id":"activity-turn",
        "arguments":json.dumps({"command":"synthetic recorded tool; never executed"})}))
    activity_rows.append(codex_row("response_item",{"type":"message","role":"assistant","turn_id":"activity-turn",
        "phase":"commentary","content":[{"type":"output_text","text":"COVERED ACTIVITY PROGRESS"}]}))
    started=codex_row("event_msg",{"type":"task_started","turn_id":"activity-turn"})
    started["timestamp"]=datetime.now(timezone.utc).isoformat()
    corpus.put("codex-page-activity","codex",[*activity_rows,started],[])
    # Include both resident and streaming Codex fields that consume native
    # bytes without contributing messages to the window or the history gap.
    hidden_payload = "HIDDEN CODEX PAYLOAD " + "q" * 100000
    malformed_items = [
        b'{"type":"event_msg","payload":{"type":"item_completed",'
        b'"item":{"text":"' + b'q' * size + b'\\q"}}}\n'
        for size in (2000, 100000)
    ]
    corpus.put("codex-heavy-window","codex",[
        codex_row("session_meta",{"id":"codex-heavy-window","cwd":"/synthetic/heavy"}),
        codex_row("compacted", {"replacement_history": [{"text": hidden_payload}]}),
        *[row(f"HEAVY ROW {index:04d} " + "x" * 12288) for index in range(449)],
        codex_row("response_item", {"type": "reasoning", "summary": [],
                                   "encrypted_content": hidden_payload}),
        codex_row("event_msg", {"type": "item_completed",
                                "item": {"text": hidden_payload[:4000]}}),
        *malformed_items],[])
    corpus.put("codex-oversized-window","codex",[
        codex_row("session_meta",{"id":"codex-oversized-window","cwd":"/synthetic/oversized"}),
        *[row(f"OLDER ROW {index:04d}") for index in range(30)],
        row("OVERSIZED LATEST " + "y" * (3 * 1024 * 1024))],[])
    corpus.put("codex-oversized-page", "codex", [
        codex_row("session_meta", {"id": "codex-oversized-page", "cwd": "/synthetic/page"}),
        *[row(f"LARGE PAGE HEAD {index}") for index in range(5)],
        row("LARGE MIDDLE " + "z" * (9 * 1024 * 1024)),
        *[row(f"LARGE PAGE TAIL {index}") for index in range(200)]], [])
    latest = [codex_row("session_meta",{"id":"codex-latest-turn","cwd":"/synthetic/latest-turn"}),
        *[row(f"OLDER TURN {index:04d}") for index in range(300)],row("LATEST TURN QUESTION")]
    for index in range(120):
        latest.extend([
            codex_row("response_item",{"type":"function_call","name":"shell_command",
                "call_id":f"latest-{index}","arguments":json.dumps({"command":f"echo latest-{index}"})}),
            codex_row("response_item",{"type":"function_call_output","call_id":f"latest-{index}",
                "output":f"LATEST TURN RESULT {index:04d} " + "z" * 8192})])
    latest.append(codex_row("response_item",{"type":"message","role":"assistant","phase":"final",
        "content":[{"type":"output_text","text":"LATEST TURN ANSWER"}]}))
    for record in latest[301:]:
        record["payload"]["turn_id"] = "latest-turn"
    corpus.put("codex-latest-turn","codex",latest,[])
    # BUG-20261006-040019-6f5686: invisible queue traffic used to occupy
    # the entire opening tail and push even the latest user input into the gap.
    for sid, tool_count, padding in (("claude-queue-window", 60, 0),
                                     ("claude-long-turn", 140, 0),
                                     ("claude-large-turn", 300, 12000)):
        queued = []
        parent = None
        for index in range(300):
            ident = f"old-{index}"
            queued.append(claude_row(sid, "user", ident, parent, f"QUEUE OLDER {index:04d}"))
            parent = ident
        queued.append(claude_row(sid, "user", "latest-user", parent, "QUEUE LATEST QUESTION"))
        parent = "latest-user"
        for index in range(tool_count):
            call, result = f"call-{index}", f"result-{index}"
            tool = claude_row(sid, "assistant", call, parent)
            tool["message"] = {"role": "assistant", "stop_reason": "tool_use", "content": [
                {"type": "tool_use", "id": call, "name": "Bash", "input": {"command": f"echo queue-{index}"}}]}
            output = claude_row(sid, "user", result, call)
            output["message"]["content"] = [{"type": "tool_result", "tool_use_id": call,
                                               "content": f"QUEUE RESULT {index:04d}" + "x" * padding}]
            queued.extend([tool, output])
            parent = result
        queued.append(claude_row(sid, "assistant", "latest-answer", parent, "QUEUE LATEST ANSWER"))
        queued.extend({"type": "queue-operation", "operation": "enqueue", "sessionId": sid,
                       "content": f"QUEUE INTERNAL {index:04d}", "timestamp": "2026-09-11T10:00:00Z"}
                      for index in range(250))
        corpus.put(sid, "claude", queued, [])
    return corpus


HOOK = """(() => {
  const timeout = window.setTimeout;
  window.__deferNextPageRender = false;
  window.__heldPageRender = null;
  window.setTimeout = (callback, delay, ...args) => {
    const stack = new Error().stack.split('\\n');
    if (delay === 0 && window.__deferNextPageRender && stack[3]?.includes('new Promise')
        && (stack[4]?.includes('renderSession') || stack[4]?.includes((window.__raceRendererName || 'renderSession') + ' ('))) {
      window.__deferNextPageRender = false;
      window.__heldRenderStack = stack;
      window.__heldRenderSeq = renderSeq;
      window.__heldPageRender = () => timeout(callback,0,...args);
      return 0;
    }
    return timeout(callback,delay,...args);
  };
})();"""


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,default=BINARY)
    args=parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="sessiondock-history-pages-") as temporary:
        corpus=build(Path(temporary))
        expected_native=native_bytes(corpus.root)
        # Pages default to 2000 events and the gap button chains pages;
        # this choreography checks one 200-event page per click.
        with isolated_server(corpus,args.binary,extra_env={"SESSIONDOCK_HISTORY_PAGE_EVENTS":"200"}) as (base,opener),sync_playwright() as playwright:
            assert get_json(opener,base,"/api/meta")["capabilities"]["history_pages"] is True
            options={"headless":True}
            if os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
                options["executable_path"]=os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE"]
            browser=playwright.chromium.launch(**options)
            try:
                context=browser.new_context(viewport={"width":1280,"height":900},service_workers="block")
                context.route("**/*",lambda request:request.continue_() if request.request.url.startswith(base+"/") else request.abort())
                context.add_init_script(HOOK)
                page=context.new_page()
                errors,requests,held=[],[],[]
                mode={"hold":False,"error":None,"invalid":False}
                page.on("pageerror",lambda error:errors.append(str(error)))
                page.on("request",lambda request:requests.append(request.url))

                def page_route(request):
                    if mode["error"]:
                        code=mode["error"]
                        mode["error"]=None
                        request.fulfill(status=code,json={"error":f"Synthetic page failure {code}","code":"history_page_test"})
                    elif mode["invalid"]:
                        mode["invalid"]=False
                        response=request.fetch()
                        invalid=response.json()
                        invalid["messages"][0]=None
                        request.fulfill(status=200,json=invalid)
                    elif mode["hold"]:
                        mode["hold"]=False
                        held.append((request,request.fetch()))
                    else:
                        request.continue_()
                page.route("**/api/messages/*/page?*",page_route)
                # Keep the existing render-race choreography with the smaller initial
                # window by yielding every ten DOM groups in this test only.
                install_small_render_batches(page, context)
                page.goto(base,wait_until="networkidle")
                page.evaluate('HISTORY_PAGE_CHAIN=false')

                def snapshot():
                    return page.evaluate(r"""(() => {const e=cache.get(viewKey(S.sel,S.agent));return {
                      uid:S.sel,agent:S.agent,text:e.msgs.map(m=>m.text),partial:e.partial,
                      end:e.end,anchor:e.anchor,version:e.version,cursor:S.cursors.get(viewKey(S.sel,S.agent))};})()""")

                def select(name,marker):
                    if page.locator(".mobile-back").is_visible():
                        page.locator(".mobile-back").click()
                    page.locator(f'#side .item[data-uid="{uid(corpus,name)}"]').click()
                    expect(page.locator("#msgs")).to_contain_text(marker)
                    expect(page.locator("#a-term")).to_be_visible()
                    expect(page.locator("#a-term")).to_have_attribute("aria-disabled", "true")

                def append(text):
                    path=corpus.paths["codex-pages"]
                    with path.open("ab") as stream:
                        stream.write(encoded(row(text)))
                    expected_native[str(path.relative_to(corpus.root))]=hashlib.sha256(path.read_bytes()).hexdigest()
                    page.wait_for_function('text=>cache.get(viewKey(S.sel,S.agent)).msgs.some(m=>m.text===text)',arg=text)

                def status(state,failed=False):
                    path=corpus.paths["codex-pages"]
                    event=codex_row("event_msg",{"type":state,"turn_id":"pages-status-turn",
                        "error":{"message":"Synthetic history page turn failure"} if failed else None})
                    event["timestamp"]=datetime.now(timezone.utc).isoformat()
                    with path.open("ab") as stream:
                        stream.write(encoded(event))
                    expected_native[str(path.relative_to(corpus.root))]=hashlib.sha256(path.read_bytes()).hexdigest()

                def release():
                    assert len(held)==1
                    request,response=held.pop()
                    request.fulfill(response=response)

                def click_page():
                    button=page.locator(".history-gap-load")
                    button.scroll_into_view_if_needed()
                    button.click()

                def settled():
                    page.wait_for_function(r"""historyPageRequests.size===0 && (() => {
                      const e=cache.get(viewKey(S.sel,S.agent));
                      return !!document.querySelector(e?.partial ? '#msgs .history-gap' : '#msgs .msg');
                    })()""")

                # Open a recent tool-heavy turn without requesting older pages.
                start=len(requests)
                select("codex-latest-turn","LATEST TURN ANSWER")
                expect(page.locator("#msgs")).to_contain_text("LATEST TURN QUESTION")
                latest=snapshot()
                assert len(latest["text"])==247 and latest["partial"]["tail"]==242
                assert latest["text"].count("z" * 4096)==120
                process=page.locator("#msgs .turn-process.folded .fold-toggle")
                if process.count():
                    process.first.click()
                group=page.locator("#msgs .grp").last
                group.locator(":scope > .fold-preview .fold-toggle").click()
                expect(group.locator(":scope > .tool-entry")).to_have_count(120)
                expect(group).not_to_contain_text("LATEST TURN RESULT")
                assert not any("tool_index=" in url for url in requests[start:])
                for index in (0,119):
                    entry=group.locator(":scope > .tool-entry").nth(index)
                    entry.get_by_text("展开全文",exact=True).click()
                    expect(entry.locator(".tool-out")).to_have_text(f"LATEST TURN RESULT {index:04d} " + "z"*8192)
                assert sum("tool_index=" in url for url in requests[start:])==2
                assert snapshot()==latest
                expect(group).to_contain_text("LATEST TURN RESULT 0000")
                expect(group).to_contain_text("LATEST TURN RESULT 0119")
                assert not any("/page?" in url for url in requests[start:])
                print("PASS latest turn: question, 120 tool tails, two exact disclosures on demand, checkpoint unchanged",flush=True)

                select("claude-queue-window", "QUEUE LATEST ANSWER")
                expect(page.locator("#msgs")).to_contain_text("QUEUE LATEST QUESTION")
                wire = get_json(opener, base, f'/api/messages/{uid(corpus,"claude-queue-window")}?window=1')
                assert sum(not m.get("silent") for m in wire["messages"]) == 205
                assert sum(m["role"] == "queue_operation" for m in wire["messages"]) == 250
                assert not page.locator("#msgs .msg").filter(has_text="QUEUE INTERNAL").count()
                checkpoint = snapshot()
                full = get_json(opener, base, f'/api/messages/{uid(corpus,"claude-queue-window")}')
                while snapshot()["partial"]:
                    click_page()
                    settled()
                assert snapshot()["text"] == [m["text"] for m in full["messages"]]
                assert snapshot()["end"] == checkpoint["end"] and snapshot()["anchor"] == checkpoint["anchor"]
                expect(page.locator("#msgs")).to_contain_text("QUEUE OLDER 0150")
                print("PASS Claude queue window: visible input/reply, retained enqueue evidence, exact page reconstruction", flush=True)

                # BUG-20261006-133153-8673e6: a real turn exceeds the 200-event
                # target. Opening/reloading must include its input, not just its
                # folded tools and final answer; older turns remain pageable.
                select("claude-long-turn", "QUEUE LATEST ANSWER")
                expect(page.locator("#msgs")).to_contain_text("QUEUE LATEST QUESTION")
                page.reload(wait_until="networkidle")
                page.evaluate('HISTORY_PAGE_CHAIN=false')
                expect(page.locator("#msgs")).to_contain_text("QUEUE LATEST QUESTION")
                expect(page.locator("#msgs")).to_contain_text("QUEUE LATEST ANSWER")
                checkpoint = snapshot()
                assert checkpoint["partial"]["tail"] == 532
                process = page.locator("#msgs .turn-process.folded .fold-toggle")
                if process.count():
                    process.last.click()
                group = page.locator("#msgs .grp").last
                group.locator(":scope > .fold-preview .fold-toggle").click()
                expect(group.locator(":scope > .tool-entry")).to_have_count(140)
                expect(group).to_contain_text("QUEUE RESULT 0000")
                expect(group).to_contain_text("QUEUE RESULT 0139")
                full = get_json(opener, base, f'/api/messages/{uid(corpus,"claude-long-turn")}')
                while snapshot()["partial"]:
                    click_page()
                    settled()
                assert snapshot()["text"] == [m["text"] for m in full["messages"]]
                assert snapshot()["end"] == checkpoint["end"] and snapshot()["anchor"] == checkpoint["anchor"]
                print("PASS long Claude turn: opening/reload retains input, 140 tool pairs, reply and exact paging", flush=True)

                select("claude-large-turn", "QUEUE LATEST ANSWER")
                bounded = snapshot()
                assert "QUEUE LATEST QUESTION" not in bounded["text"]
                # Extension still obeys the 2 MiB target, even when the turn
                # exceeds it. The gap must recover its input and every event.
                assert 200 < bounded["partial"]["tail"] - 250 < 602
                wire = get_json(opener, base, f'/api/messages/{uid(corpus,"claude-large-turn")}?window=1')
                assert len(json.dumps(wire).encode()) < 2 * 1024 * 1024
                # This fixture deliberately exceeds the small-response helper's
                # limit; the full read is only the oracle for browser paging.
                with opener.open(base + f'/api/messages/{uid(corpus,"claude-large-turn")}', timeout=20) as response:
                    full = json.load(response)
                while snapshot()["partial"]:
                    click_page()
                    settled()
                expect(page.locator("#msgs")).to_contain_text("QUEUE LATEST QUESTION")
                assert snapshot()["text"] == [m["text"] for m in full["messages"]]
                assert snapshot()["end"] == bounded["end"] and snapshot()["anchor"] == bounded["anchor"]
                print("PASS oversized turn: bounded opening, exact gap recovery and unchanged checkpoint", flush=True)

                select("codex-pages","PAGE ROW 1399")
                first=snapshot()
                assert len(first["text"])==205 and first["partial"]["omitted"]==1195
                page.wait_for_function('_es && _es.readyState===EventSource.OPEN')
                page.evaluate('window.__watchBefore=_es')

                # A real valid page response is delayed until an ordinary SSE
                # append updates the same entry and real-time cursor.
                mode["hold"]=True
                click_page()
                page.wait_for_function('historyPageRequests.size===1')
                append("APPEND DURING PAGE HTTP")
                live=snapshot()
                release();settled()
                after=snapshot()
                assert after["partial"]["head"]==205 and len(after["text"])==406
                assert after["text"][-1]=="APPEND DURING PAGE HTTP" and after["text"].count("APPEND DURING PAGE HTTP")==1
                assert after["cursor"]==live["cursor"] and after["end"]==live["end"] and after["anchor"]==live["anchor"]
                assert page.evaluate('_es===window.__watchBefore')

                # Activity-only SSE changes no messages array. Final page DOM
                # publication must nevertheless retain the newer idle state.
                status("task_complete",failed=True)
                page.wait_for_function("cache.get(viewKey(S.sel,S.agent)).activity?.state==='failed'")
                expect(page.locator("#activity [role=status]")).to_have_text("未运行")
                expect(page.locator("#activity")).to_have_attribute("data-state", "idle")
                page.locator("#activity").click()
                expect(page.get_by_role("dialog", name="完整状态")).to_contain_text("Synthetic history page turn failure")
                page.keyboard.press("Escape")
                page.evaluate("window.__deferNextPageRender=true")
                click_page()
                page.wait_for_function("window.__heldPageRender!==null")
                assert page.evaluate("document.querySelectorAll('#msgs .msg').length===0 && renderSeq===window.__heldRenderSeq")
                page.evaluate('window.__activityMessages=cache.get(viewKey(S.sel,S.agent)).msgs')
                status("task_complete")
                page.wait_for_function("cache.get(viewKey(S.sel,S.agent)).activity?.state==='idle'")
                assert page.evaluate('window.__activityMessages===cache.get(viewKey(S.sel,S.agent)).msgs')
                assert page.evaluate('renderSeq===window.__heldRenderSeq')
                page.evaluate("window.__heldPageRender();window.__heldPageRender=null")
                settled()
                expect(page.locator("#activity")).to_have_count(0)
                expect(page.locator("#msgs img")).to_have_count(1)

                # Pause the real renderer at its existing batch yield. SSE now
                # updates both cache and its temporary DOM before final publish.
                page.evaluate("window.__deferNextPageRender=true")
                click_page()
                page.wait_for_function("window.__heldPageRender!==null")
                assert page.evaluate("document.querySelectorAll('#msgs .msg').length===0 && renderSeq===window.__heldRenderSeq")
                append("APPEND DURING PAGE RENDER")
                live=snapshot()
                assert page.evaluate('renderSeq===window.__heldRenderSeq')
                assert 'PAGE ROW 1399' not in page.locator('#msgs').inner_text()
                page.evaluate("window.__heldPageRender();window.__heldPageRender=null")
                settled()
                after=snapshot()
                assert after["partial"]["head"]==605 and len(after["text"])==807
                assert after["cursor"]==live["cursor"]
                assert page.locator("#msgs").inner_text().count("APPEND DURING PAGE RENDER")==1
                assert page.locator("#msgs").inner_text().count("APPEND DURING PAGE HTTP")==1, page.locator("#msgs").inner_text()[-2000:]
                assert page.evaluate('_es===window.__watchBefore')

                # Cancel actual prepared rendering, not just an HTTP response.
                # Keep the same calibrated Promise/timer pause and empty-message
                # check. A deliberate full render may replace old history nodes;
                # only the newly selected view must survive the cancelled work.
                page.evaluate("window.__deferNextPageRender=true")
                click_page()
                page.wait_for_function("window.__heldPageRender!==null")
                assert page.evaluate("document.querySelectorAll('#msgs .msg').length===0 && renderSeq===window.__heldRenderSeq")
                prepared=snapshot()
                select("codex-other","OTHER VIEW ONLY")
                other=snapshot()
                assert page.evaluate('renderSeq>window.__heldRenderSeq')
                selected_nodes=page.evaluate_handle("[...document.querySelectorAll('#msgs .msg')]")
                try:
                    # The request map is already empty before renderSession
                    # yields. Wait behind its released timer so settled() alone
                    # cannot pass before the cancelled continuation has run.
                    page.evaluate("""() => new Promise(resolve => {
                      window.__heldPageRender();window.__heldPageRender=null;
                      setTimeout(resolve,0);
                    })""")
                    settled()
                    assert snapshot()==other, "cancelled prepared render changed the selected view"
                    expect(page.locator("#msgs")).not_to_contain_text("PAGE ROW")
                    assert selected_nodes.evaluate("""nodes => {
                      const current=[...document.querySelectorAll('#msgs .msg')];
                      return nodes.length>0 && current.length===nodes.length
                        && nodes.every((node,index)=>node.isConnected && current[index]===node);
                    }"""), "cancelled prepared render replaced the selected view's message DOM"
                finally:
                    selected_nodes.dispose()
                select("codex-pages","APPEND DURING PAGE RENDER")
                assert snapshot()["text"]==prepared["text"] and snapshot()["partial"]==prepared["partial"]

                # A view switch invalidates a captured response even if its
                # original cache entry still exists in the LRU.
                old=snapshot();mode["hold"]=True;click_page()
                select("codex-other","OTHER VIEW ONLY")
                release();settled()
                expect(page.locator("#msgs")).not_to_contain_text("PAGE ROW")
                select("codex-pages","APPEND DURING PAGE RENDER")
                assert snapshot()["partial"]["head"]==old["partial"]["head"]

                # Likewise, an actual native prefix rewrite causes an SSE
                # window reset. A previously valid held page must not reappear.
                mode["hold"]=True;click_page()
                path=corpus.paths["codex-pages"]
                changed=path.read_bytes().replace(b"PAGE ROW 0000",b"EDIT ROW 0000")
                path.write_bytes(changed)
                expected_native[str(path.relative_to(corpus.root))]=hashlib.sha256(changed).hexdigest()
                page.wait_for_function("cache.get(viewKey(S.sel,S.agent)).msgs[0].text==='EDIT ROW 0000'")
                reset=snapshot()
                assert reset["partial"] and len(reset["text"])<=205
                release();settled()
                assert snapshot()["text"]==reset["text"] and snapshot()["partial"]==reset["partial"]

                # Error UX uses deterministic transport responses. No implicit
                # full-history retry or snapshot deletion is allowed.
                previous=snapshot();mode["invalid"]=True;click_page();settled()
                assert snapshot()["text"]==previous["text"] and snapshot()["partial"]==previous["partial"]
                expect(page.locator(".history-page-error")).to_contain_text("历史分页响应与当前缺口不匹配")
                expect(page.locator("#msgs")).to_contain_text("APPEND DURING PAGE RENDER")
                expect(page.locator("#a-term")).to_have_attribute("aria-disabled", "true")
                for code in (404,409,410):
                    previous=snapshot();start=len(requests);mode["error"]=code
                    click_page();settled()
                    expect(page.locator(".history-page-error")).to_contain_text(f"Synthetic page failure {code}")
                    assert snapshot()["text"]==previous["text"] and snapshot()["cursor"]==previous["cursor"]
                    expect(page.locator(".history-gap-reload")).to_be_visible()
                    expect(page.locator("#a-term")).to_have_attribute("aria-disabled", "true")
                    assert all("/page?" in url for url in requests[start:] if "/api/messages/" in url)
                start=len(requests)
                page.evaluate("window.__deferNextPageRender=true")
                page.locator(".history-gap-reload").click()
                page.wait_for_function("window.__heldPageRender!==null")
                assert page.evaluate("document.querySelectorAll('#msgs .msg').length===0 && renderSeq===window.__heldRenderSeq")
                append("APPEND DURING GAP RELOAD RENDER")
                live=snapshot()["cursor"]
                assert page.evaluate('renderSeq===window.__heldRenderSeq')
                assert 'EDIT ROW 0000' not in page.locator('#msgs').inner_text()
                page.evaluate("window.__heldPageRender();window.__heldPageRender=null")
                settled()
                body=page.locator('#msgs').inner_text()
                assert body.count('APPEND DURING GAP RELOAD RENDER')==1
                assert body.index('APPEND DURING GAP RELOAD RENDER')>body.index('APPEND DURING PAGE RENDER')
                assert snapshot()["cursor"]==live
                expect(page.locator(".history-page-error")).to_have_count(0)
                assert any(parse_qs(urlsplit(url).query).get("window")==["1"] for url in requests[start:] if "/api/messages/" in url)

                # An explicit window reload is a reset, not an append-safe gap
                # splice. Delay its real response and accept a newer SSE first.
                mode["error"]=410;click_page();settled()
                reload_pattern="**/api/messages/*?window=1&tools=tail"
                def hold_reload(request):
                    held.append((request,request.fetch()))
                page.route(reload_pattern,hold_reload)
                page.locator(".history-gap-reload").click()
                append("APPEND DURING WINDOW RELOAD")
                live=snapshot();release();settled()
                assert snapshot()["text"]==live["text"] and snapshot()["cursor"]==live["cursor"]
                expect(page.locator(".history-page-error")).to_contain_text("实时历史已更新")
                expect(page.locator("#msgs")).to_contain_text("APPEND DURING WINDOW RELOAD")
                page.unroute(reload_pattern,hold_reload)
                page.locator(".history-gap-reload").click();settled()
                expect(page.locator(".history-page-error")).to_have_count(0)

                # Agent pages use the exact agent scope and never import the
                # main view's newly appended tail or its page cursor.
                page.locator("#a-view-switch").click()
                page.locator('#session-view-menu button[data-agent="codex-page-agent"]').click()
                expect(page.locator("#msgs")).to_contain_text("AGENT ROW 0749")
                start=len(requests)
                while snapshot()["partial"]:
                    click_page();settled()
                assert snapshot()["partial"] is None and len(snapshot()["text"])==750
                assert all(text.startswith("AGENT ROW") for text in snapshot()["text"])
                assert any(parse_qs(urlsplit(url).query).get("agent")==["codex-page-agent"] for url in requests[start:] if "/page?" in url)
                page.locator("#a-view-switch").click()
                page.locator('#session-view-menu button[data-agent=""]').click()
                expect(page.locator("#msgs")).to_contain_text("APPEND DURING PAGE RENDER")

                # Mobile sequential fills preserve the gap's viewport position
                # and retain the original tail and both concurrent SSE appends.
                page.set_viewport_size({"width":390,"height":844})
                select("codex-pages","APPEND DURING PAGE RENDER")
                while snapshot()["partial"]:
                    gap=page.locator(".history-gap")
                    gap.scroll_into_view_if_needed()
                    top=gap.bounding_box()["y"]
                    click_page();settled()
                    if snapshot()["partial"]:
                        page.wait_for_timeout(80)
                        assert abs(page.locator(".history-gap").bounding_box()["y"]-top)<12
                final=snapshot()
                assert len(final["text"])==1404 and len(set(final["text"]))==1404
                assert final["text"]==["EDIT ROW 0000",*[f"PAGE ROW {i:04d}" for i in range(1,1400)],"APPEND DURING PAGE HTTP","APPEND DURING PAGE RENDER","APPEND DURING GAP RELOAD RENDER","APPEND DURING WINDOW RELOAD"]
                expect(page.locator(".history-gap-load")).to_have_count(0)
                expect(page.locator("#a-term")).to_be_visible()
                assert page.evaluate("document.documentElement.scrollWidth<=innerWidth")

                # Opening a multi-MiB history transfers only a small recent
                # window. Read the actual HTTP body as well as the UI cache;
                # shrinking the DOM alone must not satisfy this regression.
                page.set_viewport_size({"width":1280,"height":900})
                for name,marker in (("codex-heavy-window","HEAVY ROW 0448"),
                                    ("codex-oversized-window","OVERSIZED LATEST")):
                    start=len(requests)
                    opening=[]
                    def capture_open(route):
                        response=route.fetch()
                        opening.append(response.body())
                        route.fulfill(response=response)
                    page.route("**/api/messages/*?window=1&tools=tail",capture_open)
                    select(name,marker)
                    page.unroute("**/api/messages/*?window=1&tools=tail",capture_open)
                    assert len(opening)==1
                    wire=json.loads(opening[0])
                    recent=snapshot()
                    assert recent["partial"] and recent["text"]==[m["text"] for m in wire["messages"]]
                    assert not any("/page?" in url for url in requests[start:])
                    if name=="codex-heavy-window":
                        tail=wire["partial"]["tail"]
                        assert 100<=tail<200 and len(wire["messages"])<205
                        assert len(opening[0])<2*1024*1024
                        assert wire["end"]==corpus.paths[name].stat().st_size
                        assert wire["message_total"]==449
                        assert wire["messages"][0]["event_kind"]=="compact"
                        warnings=wire["meta"]["migration_warnings"]
                        assert "跳过未知的Codex event_msg：item_completed ×1" in warnings
                        assert "跳过无效的JSONL 记录 ×2" in warnings
                        assert recent["text"][-tail:]==[f"HEAVY ROW {i:04d} "+"x"*12288 for i in range(449-tail,449)]
                    else:
                        assert len(wire["messages"])==1
                        assert recent["text"]==["OVERSIZED LATEST "+"y"*(3*1024*1024)]
                    live=recent["cursor"]
                    while snapshot()["partial"]:
                        click_page();settled()
                    restored=snapshot()
                    expected=(["已压缩", *[f"HEAVY ROW {i:04d} "+"x"*12288 for i in range(449)]]
                              if name=="codex-heavy-window" else
                              [*[f"OLDER ROW {i:04d}" for i in range(30)],recent["text"][-1]])
                    assert restored["text"]==expected and restored["cursor"]==live
                    print(f"PASS {name}: opening {len(opening[0])} bytes, {len(wire['messages'])} messages; complete history restored")

                # A soft page target must not reject a larger individual event.
                select('codex-oversized-page', 'LARGE PAGE TAIL 199')
                large = snapshot()
                assert large['partial']['omitted'] == 1
                page.locator('.history-gap-backward').click()
                settled()
                expect(page.locator('.history-gap')).to_have_count(0)
                restored = snapshot()
                assert restored['text'][5] == 'LARGE MIDDLE ' + 'z' * (9 * 1024 * 1024)
                assert restored['text'][:5] + restored['text'][6:] == large['text']
                assert restored['cursor'] == large['cursor']
                print('PASS oversized middle: backward page preserves a complete event above the soft 8 MiB grouping target', flush=True)
                # Exercise the real covered-activity handler in Chromium with a
                # synthetic duplicate packet. It deliberately changes a message
                # in-place, without a native rewrite/reset or a new msgs array.
                page.set_viewport_size({"width":1280,"height":900})
                select("codex-page-activity","COVERED ACTIVITY PROGRESS")
                page.evaluate("window.__deferNextPageRender=true")
                click_page();page.wait_for_function("window.__heldPageRender!==null")
                assert page.evaluate("document.querySelectorAll('#msgs .msg').length===0 && renderSeq===window.__heldRenderSeq")
                page.evaluate(r"""(() => {
                  const e=cache.get(viewKey(S.sel,S.agent));window.__coveredMessages=e.msgs;
                  applyCoveredActivity(S.sel,S.agent,e,{activity_changed:true,activity:{
                    state:'aborted',turn_id:'activity-turn',reason:'SYNTHETIC COVERED INTERRUPT',
                    ts:new Date(Date.now()+1000).toISOString()}});
                })()""")
                assert page.evaluate('window.__coveredMessages===cache.get(viewKey(S.sel,S.agent)).msgs && window.__coveredMessages.at(-1).interrupted===true')
                page.evaluate("window.__heldPageRender();window.__heldPageRender=null")
                settled()
                expect(page.locator("#msgs .native-interrupted")).to_contain_text("COVERED ACTIVITY PROGRESS")
                expect(page.locator("#msgs .native-interrupted")).to_have_count(1)
                expect(page.locator('#msgs .turn-process[data-interrupted="true"]')).to_have_count(1)
                assert not errors,errors
                assert all(url.startswith(base+"/") for url in requests),requests
                assert all("/page?" in url or "window=1" in url or "start=" in url or "tool_index=" in url for url in requests if "/api/messages/" in url), "unbounded full-history fetch occurred"
                assert native_bytes(corpus.root)==expected_native,"native bytes changed outside owned test mutations"
                print("PASS history pages: bounded ordered pages, exact agent scope, HTTP/render/reload SSE races, cancelled prepared render preserves selected view/DOM, activity-only/covered interruption, invalid payload preservation, stale view/reset responses discarded, explicit404/409/410 recovery, mobile gap anchor, console, no full-history fetch")
            finally:
                browser.close()


if __name__=="__main__":
    main()
