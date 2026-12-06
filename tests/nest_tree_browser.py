#!/usr/bin/env python3
"""Sidebar nesting: subagents and spawned sessions indent under their spawner.

Isolated Rust server over a synthetic corpus, Playwright Chromium, desktop and 390 px. Every field the
tree reads is published by this backend from the corpus itself: legacy ``spawned_by`` is migrated into ``nest_parent`` from
session-metadata.json (the record the process scan writes once), ``agent_items[].active`` is the
sidecar's open turn, and ``continued_in`` is the tail ``continued-in`` record. Mid-test
list changes are made on disk and reach the page through a forced rescan plus the page's own sig
poll. The synthetic corpus has no matching CLI process, so the real live endpoint stays empty.
"""
from __future__ import annotations


import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import tempfile

from playwright.sync_api import sync_playwright, expect

from browser_runtime import choose_toolbar_option
from history_fixtures import (BINARY, Corpus, claude_row, codex_message, codex_row, encoded, get_json,
                            isolated_server)

DAY = "2026-09-11T"
SPAWNED = {"nest-child-b": {"source": "claude", "sid": "nest-root-a"},
           "nest-grandchild-c": {"source": "grok", "sid": "nest-child-b"},
           "nest-orphan-d": {"source": "claude", "sid": "sid-gone"},
           # A continued session inherits the old process's environment: the scan records the old
           # session as its spawner, and the tree must not nest the continuation under it.
           "nest-new": {"source": "claude", "sid": "nest-old"}}


def stamp(hhmm):
    return f"{DAY}{hhmm}:00Z"


def claude_lines(data, sid, title, cwd, hhmm, tail=(), created=None):
    rows = [claude_row(sid, "user", "u0", None, title, cwd=cwd, timestamp=stamp(created or hhmm)),
            claude_row(sid, "assistant", "a0", "u0", f"reply {title}", cwd=cwd, timestamp=stamp(hhmm)), *tail]
    data.put(sid, "claude", rows, [title, f"reply {title}"])


def grandchild_rows(title):
    return [codex_row("session_meta", {"id": "nest-grandchild-c", "cwd": "/proj/alpha", "timestamp": stamp("09:00")}),
            codex_message("user", title), codex_message("assistant", f"reply {title}")]


def pin_grandchild(data):
    # A Codex row's `updated` is the file mtime: pin it between D (08:30) and A (10:00).
    when = datetime(2026, 9, 11, 9, 0, tzinfo=timezone.utc).timestamp()
    os.utime(data.paths["nest-grandchild-c"], (when, when))


def rename_grandchild(data, title):
    with (data.root / "session_index.jsonl").open("ab") as index:
        index.write(encoded({"id": "nest-grandchild-c", "thread_name": title, "updated_at": stamp("09:00")}))


def grok_uid(directory: Path) -> str:
    return "grok:" + hashlib.sha1(str(directory).encode()).hexdigest()[:16]


def corpus(root: Path) -> Corpus:
    data = Corpus(root)
    for source in ("claude", "codex", "grok"):
        (root / source).mkdir(parents=True)
    claude_lines(data, "nest-root-a", "Root A", "/proj/alpha", "10:00", created="08:00")
    claude_lines(data, "nest-orphan-d", "Orphan D", "/proj/alpha", "08:30")
    claude_lines(data, "nest-alone-e", "Standalone E", "/proj/gamma", "07:00")
    agents = data.paths["nest-root-a"].with_suffix("") / "subagents"
    agents.mkdir(parents=True)
    # x's last turn is open (no end_turn) and A's transcript carries no stop notice for it: active.
    for agent, title, kind, start, end, stop in (("x", "Agent X still working", "Explore", "09:00", "09:30", "tool_use"),
                                                 ("y", "Agent Y finished", "general-purpose", "10:00", "10:30", "end_turn")):
        answer = claude_row("nest-root-a", "assistant", f"{agent}-a", f"{agent}-u", f"{title} answer",
                            isSidechain=True, agentId=agent, timestamp=stamp(end))
        answer["message"]["stop_reason"] = stop
        path = agents / f"agent-{agent}.jsonl"
        path.write_bytes(b"".join(encoded(row) for row in [
            claude_row("nest-root-a", "user", f"{agent}-u", None, f"{title} question", isSidechain=True,
                       agentId=agent, timestamp=stamp(start)), answer]))
        path.with_suffix(".meta.json").write_text(json.dumps({"description": title, "agentType": kind}))
    data.put("nest-grandchild-c", "codex", grandchild_rows("Grandchild C"), ["Grandchild C", "reply Grandchild C"])
    pin_grandchild(data)
    grok = root / "grok/project-nest/nest-child-b"
    grok.mkdir(parents=True)
    (grok / "chat_history.jsonl").write_text(
        json.dumps({"type": "user", "prompt_index": 1, "content": [{"type": "text", "text": "Child B"}]}) + "\n"
        + json.dumps({"type": "assistant", "content": [{"type": "text", "text": "reply Child B"}]}) + "\n")
    (grok / "summary.json").write_text(json.dumps({
        "info": {"id": "nest-child-b", "cwd": "/proj/beta"}, "generated_title": "Child B",
        "created_at": stamp("08:45"), "last_active_at": stamp("11:00")}))
    # spawned_by lives in the metadata document the process scan writes (the former metadata_suite seeded it the
    # same way); uids are path hashes, so the continuation written mid-test is seeded before its file exists.
    data.paths["nest-new"] = root / "claude/project-history/nest-new.jsonl"
    uid = {sid: grok_uid(grok) if sid == "nest-child-b" else data.uid(sid) for sid in SPAWNED}
    state = root / "state"
    state.mkdir(mode=0o700)
    state.chmod(0o700)
    document = state / "session-metadata.json"
    document.write_text(json.dumps({"schema_version": 1, "revision": 1, "sessions": {
        **{uid[sid]: {"spawned_by": parent} for sid, parent in SPAWNED.items()},
        data.uid("nest-alone-e"): {"spawned_by": {"source": "claude", "sid": "nest-root-a"}, "nest_independent": True},
        uid["nest-orphan-d"]: {"spawned_by": {"source": "claude", "sid": "nest-root-a"}, "nest_parent": SPAWNED["nest-orphan-d"]}}}) + "\n")
    document.chmod(0o600)
    return data


ROWS_JS = """() => [...document.querySelectorAll('#side .item')].map(n => ({
  key: n.dataset.key, uid: n.dataset.uid || null, agent: n.dataset.agent || null,
  depth: +n.dataset.depth, group: n.closest('.group').dataset.key,
  sel: n.classList.contains('sel'), closed: n.classList.contains('nest-closed'),
  caret: !!n.querySelector('.nest-caret'),
  pad: n.querySelector(':scope > .ico').getBoundingClientRect().left - n.getBoundingClientRect().left,
  caretX: (c => c ? c.getBoundingClientRect().left + c.getBoundingClientRect().width / 2 : null)(n.querySelector('.nest-caret')),
  gheadCaretX: (c => c.getBoundingClientRect().left + c.getBoundingClientRect().width / 2)(n.closest('.group').querySelector('.ghead .caret')),
  dot: !!n.querySelector('.item-status.visible')}))"""
MARKS_JS = """() => [...document.querySelectorAll('#side .item.agent')].map(n =>
  ({mark: !!n.querySelector(':scope > .ico > .agent-mark svg'), icon: n.querySelector(':scope > .ico > .source-icon')?.dataset.source,
    opacity: getComputedStyle(n.querySelector(':scope > .ico > .source-icon')).opacity}))"""


def to_list(page):
    if page.evaluate('document.body.classList.contains("mobile-detail")'):
        page.locator(".dhead .mobile-back").first.click()
        page.wait_for_function('!document.body.classList.contains("mobile-detail")')


def open_item_menu(page, uid):
    page.locator(f'#side .item[data-uid="{uid}"]').click(button="right")
    page.locator("#item-menu").wait_for(state="visible")
    actions = page.locator('#item-menu button').evaluate_all("""buttons => buttons.map(b => ({
      act: b.dataset.act, visible: !b.hidden && b.offsetHeight > 0,
      disabled: b.getAttribute('aria-disabled') === 'true',
      color: getComputedStyle(b).color,
    }))""")
    assert [a['act'] for a in actions] == ['start-sdk', 'start-cli', 'copy-identity', 'pick', 'group', 'attach', 'detach', 'hide', 'stop-tree', 'clone', 'delete-tree', 'delete'], actions
    assert all(a['visible'] for a in actions if a['act'] != 'stop-tree'), actions
    muted = page.locator('#item-menu').evaluate("m => getComputedStyle(m).getPropertyValue('--muted').trim()")
    expected_color = page.evaluate("color => { const b = document.createElement('b'); b.style.color = color; document.body.append(b); const result = getComputedStyle(b).color; b.remove(); return result; }", muted)
    assert all(a['color'] == expected_color for a in actions if a['disabled']), actions
    # An actual click and keyboard activation on an unavailable action keep
    # the menu open and cannot start a stop/delete/attach operation.
    disabled = page.locator('#item-menu button[aria-disabled="true"]').first
    disabled.click(force=True)
    disabled.focus()
    page.keyboard.press('Enter')
    assert page.locator('#item-menu').is_visible()


def session_depth(page, uid):
    return page.evaluate(
        "uid => { const n = document.querySelector(`#side .item[data-uid=\"${uid}\"]`); return n ? +n.dataset.depth : null; }",
        uid)


def opened(page, uid, agent=None):
    page.wait_for_function("([uid, agent]) => S.sel === uid && S.agent === agent && _es && _esUid === uid",
                           arg=[uid, agent])


def poll(page, server, predicate):
    """A disk change reaches the list the way a live one does: the index rescans (forced here instead
    of waiting out its 500 ms check TTL) and the page's own sig poll patches or redraws the sidebar."""
    get_json(*server, "/api/sessions?force=1")
    page.evaluate("pollSessions()")
    page.wait_for_function(predicate)


def check_page(page, uid, data, server, width):
    rows = lambda: page.evaluate(ROWS_JS)  # noqa: E731
    A, B, C, D, E = (uid[k] for k in ("a", "b", "c", "d", "e"))
    toggle = page.locator("#nest-toggle")
    assert toggle.is_visible(), "the nest toggle must be visible in the header"
    assert not page.evaluate("S.nest") and toggle.get_attribute("aria-pressed") == "false"

    # Flat: spawned sessions stay roots, but subagent rows still hang under their
    # owner with a caret of their own; B in its own directory group.
    flat = rows()
    assert [(r["uid"], r["agent"], r["depth"]) for r in flat] == [
        (B, None, 0), (A, None, 0), (None, "y", 1), (None, "x", 1),
        (C, None, 0), (D, None, 0), (E, None, 0)], flat
    assert [r["caret"] for r in flat] == [False, True, False, False, False, False, False], flat
    assert len({r["group"] for r in flat}) == 3, flat
    base_pad = flat[0]["pad"]       # icon offset from the row's left edge (every row has the lead slot)
    assert flat[2]["pad"] > base_pad and flat[2]["pad"] == flat[3]["pad"], flat
    # The flat caret folds only the agent rows; the same set drives both modes.
    flat_caret = page.locator(f'#side .item[data-uid="{A}"] .nest-caret')
    assert "2 项" in flat_caret.get_attribute("title")
    flat_caret.click()
    assert [(r["uid"], r["agent"]) for r in rows()] == [
        (B, None), (A, None), (C, None), (D, None), (E, None)]
    assert page.evaluate("[...S.nestClosed]") == [A]
    flat_caret.click()
    assert [r["agent"] for r in rows() if r["agent"]] == ["y", "x"]
    assert page.evaluate("[...S.nestClosed]") == []

    # Nested: B (with C) leaves the beta group for A's subtree; the two
    # transcript agents retain backend order; D (spawner gone) and E stay roots.
    toggle.click()
    assert page.evaluate("S.nest") and toggle.get_attribute("aria-pressed") == "true"
    assert page.evaluate('JSON.parse(localStorage.getItem("sessiondock.nest"))') is True
    tree = rows()
    expect = [(A, None, 0), (B, None, 1), (C, None, 2), (A, "y", 1), (A, "x", 1), (D, None, 0), (E, None, 0)]
    got = [(r["uid"] or r["key"].split("#")[0], r["agent"], r["depth"]) for r in tree]
    assert got == expect, got
    assert len({r["group"] for r in tree}) == 2 and tree[0]["group"] == tree[5]["group"], tree
    assert [r["group"] for r in tree[:5]] == [tree[0]["group"]] * 5, tree
    assert page.evaluate('key => [...document.querySelectorAll(".group")].find(g => g.dataset.key === key)'
                         '.querySelector(".gcount").textContent', tree[0]["group"]) == "4"
    assert [r["caret"] for r in tree] == [True, True, False, False, False, False, False], tree
    assert not tree[3]["dot"] and not tree[4]["dot"], tree
    marks = page.evaluate(MARKS_JS)
    assert marks and all(m["mark"] and m["icon"] == "claude" and m["opacity"] == "1" for m in marks), marks
    # Indent: the icon moves right with depth and lines up per depth; a root's caret shares the group
    # caret's column; a child's caret sits one indent step further right. Roots keep the flat pad
    # because the lead slot exists in both modes.
    pads = [r["pad"] for r in tree]
    assert pads[0] == base_pad and pads[1] > pads[0] and pads[2] > pads[1] == pads[3] == pads[4], pads
    assert pads[5] == pads[6] == pads[0], pads
    assert all(r["pad"] < width / 3 for r in tree), pads
    assert abs(tree[0]["caretX"] - tree[0]["gheadCaretX"]) < 1, (tree[0]["caretX"], tree[0]["gheadCaretX"])
    assert abs(tree[1]["caretX"] - (tree[0]["caretX"] + (pads[1] - pads[0]))) < 1, (tree[1]["caretX"], tree[0]["caretX"], pads)
    assert not [r for r in tree if r["sel"]]
    # The backend advertises process discovery and this synthetic corpus has no
    # matching processes, so the active count and filtered list are empty.
    assert page.locator("#session-active").text_content() == "0"
    page.locator("#livecount").click()
    assert page.evaluate("S.activeOnly") is True
    assert rows() == []
    page.locator("#allcount").click()
    assert page.evaluate("S.activeOnly") is False and len(rows()) == 7

    # A subagent row opens its view and is the only lit row.
    page.locator('#side .item.agent[data-agent="y"]').click()
    page.wait_for_function('document.querySelector(".dhead h2")?.textContent.includes("Agent Y finished")')
    assert page.evaluate("[S.sel, S.agent]") == [A, "y"]
    opened(page, A, "y")
    assert [r["key"] for r in rows() if r["sel"]] == [A + "#y"]

    # Grandchild C: the title bar carries no spawner link any more; the sidebar leads back to B.
    to_list(page)
    page.evaluate("uid => openSession(uid)", C)
    page.wait_for_function('document.querySelector(".dhead h2")?.textContent.includes("Grandchild C")')
    opened(page, C)
    assert page.locator(".dhead .meta-spawner").count() == 0
    to_list(page)
    page.locator(f'#side .item[data-uid="{B}"]').click()
    page.wait_for_function('document.querySelector(".dhead h2")?.textContent.includes("Child B")')
    assert page.evaluate("[S.sel, S.agent]") == [B, None]
    opened(page, B)

    # A caret changes only its own visible branch. Nested folds preserve the
    # selected descendant, ancestor counts and unrelated row/heading elements.
    to_list(page)
    page.evaluate("""async () => {
      // Initial details add cursor anchors/warnings to list summaries. Publish
      // that real metadata change before checking an unchanged repeated open.
      await syncSession(S.sel, S.agent);
      renderSide();
    }""")
    page.locator(f'#side .item[data-uid="{C}"]').click()
    opened(page, C)
    to_list(page)
    page.evaluate("""async () => {
      // The actual repeated click above reconciles cached details. Exact
      // no-op metadata must preserve the already published tree snapshot.
      await syncSession(S.sel, S.agent);
      window.__nestCalls = {render: 0, group: 0};
      window.__nestOutside = [];
      window.__nestInside = false;
      window.__nestRenderSide = renderSide;
      window.__nestGroupBy = groupBy;
      window.__nestToggle = toggleNestFold;
      toggleNestFold = function(...args) {
        __nestInside = true;
        try { return __nestToggle(...args); } finally { __nestInside = false; }
      };
      // Cached-session synchronization and periodic list refreshes may finish
      // between clicks. Count only work performed by the actual caret handler.
      renderSide = function(...args) {
        if (__nestInside) __nestCalls.render++;
        else __nestOutside.push(new Error().stack);
        return __nestRenderSide(...args);
      };
      groupBy = function(...args) {
        if (__nestInside) __nestCalls.group++;
        return __nestGroupBy(...args);
      };
    }""")
    page.evaluate("""uid => {
      window.__unrelatedNestRow = document.querySelector(`.item[data-uid="${uid}"]`);
      window.__unrelatedNestHead = __unrelatedNestRow.closest('.group').querySelector('.ghead');
    }""", E)
    a_caret = page.locator(f'#side .item[data-uid="{A}"] .nest-caret')
    b_caret = page.locator(f'#side .item[data-uid="{B}"] .nest-caret')
    b_caret.click()
    assert page.locator(f'#side .item[data-uid="{C}"]').count() == 0
    assert "3 项" in a_caret.get_attribute('title')
    assert page.locator(f'#side .item[data-uid="{A}"]').locator('..').locator('..').locator('.gcount').text_content() == '3'
    a_caret.click()
    assert page.locator(f'#side .item[data-uid="{B}"]').count() == 0
    a_caret.click()
    assert b_caret.get_attribute('aria-expanded') == 'false'
    assert page.locator(f'#side .item[data-uid="{C}"]').count() == 0
    b_caret.click()
    assert "4 项" in a_caret.get_attribute('title')
    assert 'sel' in page.locator(f'#side .item[data-uid="{C}"]').get_attribute('class').split()
    assert page.evaluate('({row: __unrelatedNestRow.isConnected, head: __unrelatedNestHead.isConnected})') == {'row': True, 'head': True}
    assert page.evaluate('__nestCalls') == {'render': 0, 'group': 0}, page.evaluate('({calls: __nestCalls, outside: __nestOutside})')
    # Subsequent full polling must recognize rows inserted by the local path.
    page.evaluate("""uid => {
      window.__unfoldedNestRow = document.querySelector(`.item[data-uid="${uid}"]`);
      renderSide = __nestRenderSide; groupBy = __nestGroupBy; toggleNestFold = __nestToggle;
      renderSide();
    }""", C)
    page.wait_for_function("__unfoldedNestRow === document.querySelector('.item[data-uid=\"' + __unfoldedNestRow.dataset.uid + '\"]')")
    assert page.evaluate('__unfoldedNestRow.isConnected')
    page.evaluate('setPicking(true)')
    b_caret.click()
    group_pick = page.locator(f'#side .item[data-uid="{A}"]').locator('..').locator('..').locator('.ghead-pick')
    group_pick.click()
    assert C not in page.evaluate('[...pickedSessions]')
    b_caret.click()
    assert group_pick.evaluate('(node) => node.indeterminate')
    group_pick.click()
    assert C in page.evaluate('[...pickedSessions]')
    page.locator('#side-pick-cancel').click()

    # Caret: fold A's whole subtree (4 items), persisted across a reload; click again to unfold.
    to_list(page)
    caret = page.locator(f'#side .item[data-uid="{A}"] .nest-caret')
    assert caret.get_attribute("aria-expanded") == "true" and "4 项" in caret.get_attribute("title")
    caret.click()
    folded = rows()
    assert [r["depth"] for r in folded] == [0, 0, 0] and folded[0]["closed"], folded
    assert caret.get_attribute("aria-expanded") == "false"
    assert page.evaluate("[...S.nestClosed]") == [A]
    # Selecting a folded parent opens the conversation without opening its
    # children. Repeat through the cache, then reload the selected URL.
    for attempt in range(2):
        page.locator(f'#side .item[data-uid="{A}"] .t').click()
        opened(page, A)
        page.wait_for_function('document.querySelector("#msgs")?.textContent.includes("reply Root A")')
        assert caret.get_attribute('aria-expanded') == 'false'
        assert page.locator(f'#side .item[data-uid="{B}"]').count() == 0
        assert page.evaluate('[...S.nestClosed]') == [A]
        if attempt == 0:
            to_list(page)
    # On mobile, returning to the list clears the session link. Reload while
    # the detail is open so this still exercises restoring the selected URL.
    page.wait_for_function("new URL(location.href).searchParams.get('sid') === 'claude:nest-root-a'")
    page.reload()
    page.wait_for_function("S.sessions.length === 5")
    opened(page, A)
    to_list(page)
    assert page.evaluate("S.nest") and [r["depth"] for r in rows()] == [0, 0, 0], rows()
    page.locator(f'#side .item[data-uid="{A}"] .nest-caret').click()
    assert [r["depth"] for r in rows()] == [0, 1, 2, 1, 1, 0, 0], rows()

    # A list refresh that keeps the tree shape patches nodes in place.
    page.evaluate(f"document.querySelector('#side .item[data-uid=\"{C}\"]').__mark = 1")
    rename_grandchild(data, "Grandchild C renamed")
    poll(page, server, 'S.sessions.some(s => s.title === "Grandchild C renamed")')
    assert page.evaluate(f"document.querySelector('#side .item[data-uid=\"{C}\"]').__mark") == 1
    assert [(r["key"], r["depth"]) for r in rows()] == [
        (A, 0), (B, 1), (C, 2), (A + "#y", 1), (A + "#x", 1), (D, 0), (E, 0)]
    # Refresh while the branch is folded, then reveal the latest metadata.
    page.locator(f'#side .item[data-uid="{B}"] .nest-caret').click()
    rename_grandchild(data, "Grandchild C")
    poll(page, server, 'S.sessions.some(s => s.title === "Grandchild C")')
    assert page.locator(f'#side .item[data-uid="{C}"]').count() == 0
    page.locator(f'#side .item[data-uid="{B}"] .nest-caret').click()
    assert page.locator(f'#side .item[data-uid="{C}"] .t').text_content() == 'Grandchild C'

    # compact/continue keeps only the newest session of the chain: the old file's row is hidden
    # (its spawned_by-recorded continuation is not its child), opening the old uid follows to the new one.
    claude_lines(data, "nest-old", "Old continued", "/proj/alpha", "12:00")
    old_uid = data.uid("nest-old")
    poll(page, server, 'S.sessions.length === 6')
    to_list(page)
    open_item_menu(page, E)
    page.locator('#item-menu [data-act="attach"]').click()
    page.wait_for_function("S.nestAttach")
    page.locator(f'#side .item[data-uid="{old_uid}"]').click()
    page.wait_for_function("uid => S.sessions.find(s => s.uid === uid).nest_parent?.sid === 'nest-old'", arg=E)
    claude_lines(data, "nest-old", "Old continued", "/proj/alpha", "12:00",
                 tail=[{"type": "continued-in", "continuedInSessionId": "nest-new", "sessionId": "nest-old"}])
    claude_lines(data, "nest-new", "New continued", "/proj/alpha", "12:30")
    new_uid, old_uid = uid["new"], data.uid("nest-old")
    get_json(*server, "/api/sessions?force=1")
    get_json(*server, "/api/live?force=1")
    poll(page, server, 'S.sessions.length === 7 && S.sessions.some(s => s.continued_in)')
    assert page.evaluate("uid => S.sessions.find(s => s.uid === uid).continued_in", old_uid) == new_uid
    assert page.evaluate("uid => !S.sessions.find(s => s.uid === uid).nest_parent", new_uid)
    continued = rows()
    listed = [r["uid"] for r in continued if not r["agent"]]
    assert new_uid in listed and old_uid not in listed, listed
    assert next(r["depth"] for r in continued if r["uid"] == new_uid) == 0
    assert session_depth(page, E) == 1
    assert page.evaluate("([p, w]) => nestDescendantUids(p).has(w)", [new_uid, E])
    to_list(page)
    page.evaluate("uid => openSession(uid)", old_uid)
    page.wait_for_function("uid => S.sel === uid", arg=new_uid)
    page.wait_for_function('document.querySelector(".dhead h2")?.textContent.includes("New continued")')
    opened(page, new_uid)
    assert [r["uid"] for r in rows() if r["sel"]] == [new_uid]
    to_list(page)
    open_item_menu(page, E)
    page.locator('#item-menu [data-act="detach"]').click()
    page.wait_for_function("uid => !S.sessions.find(s => s.uid === uid).nest_parent", arg=E)
    for sid in ("nest-old", "nest-new"):
        data.paths.pop(sid).unlink()
    poll(page, server, "S.sessions.length === 5")
    to_list(page)

    # Right-click: detach B from A, manually attach it again, attach E under A, cancel attach.
    open_item_menu(page, B)
    page.locator('#item-menu [data-act="detach"]').click()
    page.wait_for_function("uid => { const n = document.querySelector(`#side .item[data-uid=\"${uid}\"]`); return n && +n.dataset.depth === 0; }", arg=B)
    assert session_depth(page, C) == 1
    poll(page, server, "S.sessions.every(s => !('spawned_by' in s) && !('nest_independent' in s))")
    assert session_depth(page, B) == 0
    open_item_menu(page, B)
    page.locator('#item-menu [data-act="attach"]').click()
    page.locator(f'#side .item[data-uid="{A}"]').click()
    page.wait_for_function("uid => { const n = document.querySelector(`#side .item[data-uid=\"${uid}\"]`); return n && +n.dataset.depth === 1; }", arg=B)
    assert session_depth(page, C) == 2
    open_item_menu(page, E)
    page.locator('#item-menu [data-act="attach"]').click()
    page.wait_for_function("S.nestAttach && !document.querySelector('#side-tools').hidden")
    page.locator("#side-pick-cancel").click()
    page.wait_for_function("!S.nestAttach")
    assert session_depth(page, E) == 0
    open_item_menu(page, E)
    page.locator('#item-menu [data-act="attach"]').click()
    page.wait_for_function("S.nestAttach")
    page.locator(f'#side .item[data-uid="{A}"]').click()
    page.wait_for_function("uid => { const n = document.querySelector(`#side .item[data-uid=\"${uid}\"]`); return n && +n.dataset.depth === 1; }", arg=E)
    open_item_menu(page, E)
    page.locator('#item-menu [data-act="detach"]').click()
    page.wait_for_function("uid => { const n = document.querySelector(`#side .item[data-uid=\"${uid}\"]`); return n && +n.dataset.depth === 0; }", arg=E)

    # A missing or filtered parent must not prevent clearing the saved attachment.
    open_item_menu(page, D)
    if page.evaluate("uid => !!S.sessions.find(s => s.uid === uid).nest_parent", D):
        page.locator('#item-menu [data-act="detach"]').click()
        page.wait_for_function("uid => !S.sessions.find(s => s.uid === uid).nest_parent", arg=D)
    else:
        assert page.locator('#item-menu [data-act="detach"]').get_attribute('aria-disabled') == 'true'
        page.keyboard.press('Escape')

    # Flat again: attached sessions return to roots; subagents stay under A.
    page.locator("#nest-flat").click()
    back = rows()
    assert [(r["uid"], r["agent"], r["depth"]) for r in back] == [
        (B, None, 0), (A, None, 0), (None, "y", 1), (None, "x", 1),
        (C, None, 0), (D, None, 0), (E, None, 0)], back
    assert page.locator("#side .item.agent").count() == 2


def check_hidden_spawner(browser, binary, root, width):
    """BUG-20260922-081423-93ca71: a rewind hides the recorded spawner."""
    data = Corpus(root)
    for source in ("claude", "codex", "grok"):
        (root / source).mkdir(parents=True)

    def put(sid, parent=None):
        meta = {"id": sid, "cwd": "/proj/nest-rewind", "timestamp": stamp("12:00")}
        if parent:
            meta.update(forked_from_id=parent, history_base={
                "thread_id": parent, "end_byte_offset": data.paths[parent].stat().st_size})
        data.put(sid, "codex", [codex_row("session_meta", meta),
                                codex_message("user", sid), codex_message("assistant", "reply " + sid)], [])
        return data.uid(sid)

    parent, worker = put("spawner"), put("worker")
    state = root / "state"
    state.mkdir(mode=0o700)
    document = state / "session-metadata.json"
    relation = {"source": "codex", "sid": "spawner"}
    document.write_text(json.dumps({"schema_version": 1, "revision": 1,
                                   "sessions": {worker: {"spawned_by": relation}}}))
    document.chmod(0o600)
    with isolated_server(data, binary, state_dir=state) as (base, opener):
        context = browser.new_context(viewport={"width": width, "height": 900}, service_workers="block")
        page = context.new_page()
        errors = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.goto(base, wait_until="networkidle")
        choose_toolbar_option(page, "nest", "nested")
        page.wait_for_function("S.sessions.length === 2")
        assert session_depth(page, worker) == 1
        # Real list refresh after new native files appear; no invented browser row fields.
        fork = put("rewind-one", "spawner")
        poll(page, (opener, base), "S.sessions.length === 3")
        assert session_depth(page, parent) is None
        assert session_depth(page, worker) == 1, "worker escaped when its spawner became hidden"
        leaf = put("rewind-two", "rewind-one")
        poll(page, (opener, base), "S.sessions.length === 4")
        assert session_depth(page, fork) is None
        assert session_depth(page, worker) == 1
        assert page.evaluate(("uid => nestDescendantUids(uid).has(" + json.dumps(worker) + ")"), leaf)
        caret = page.locator(f'#side .item[data-uid="{leaf}"] .nest-caret')
        caret.click()
        assert session_depth(page, worker) is None
        caret.click()
        page.locator(f'#side .item[data-uid="{worker}"]').click()
        opened(page, worker)
        page.wait_for_function('document.querySelector("#msgs")?.textContent.includes("reply worker")')
        to_list(page)
        open_item_menu(page, worker)
        page.locator('#item-menu [data-act="detach"]').click()
        page.wait_for_function("uid => S.sessions.find(s => s.uid === uid).nest_parent == null", arg=worker)
        assert session_depth(page, worker) == 0
        open_item_menu(page, worker)
        page.locator('#item-menu [data-act="attach"]').click()
        page.locator(f'#side .item[data-uid="{leaf}"]').click()
        page.wait_for_function("uid => !!S.sessions.find(s => s.uid === uid).nest_parent", arg=worker)
        assert session_depth(page, worker) == 1
        # An explicit attachment to the successor stays there when the old parent is shown.
        page.locator(f'#side .item[data-uid="{leaf}"]').click()
        opened(page, leaf)
        page.locator("#a-fork-chain").click()
        page.locator(f'#fork-chain-menu .chain-row[data-uid="{parent}"] .chain-toggle').click()
        page.wait_for_function("uid => S.sessions.find(s => s.uid === uid).fork_parent_visible", arg=parent)
        to_list(page)
        assert not page.evaluate("([p, w]) => nestDescendantUids(p).has(w)", [parent, worker])
        assert page.evaluate("([p, w]) => nestDescendantUids(p).has(w)", [leaf, worker])
        # Filtering an ordinary visible parent must still leave a root; node/source identity is scoped.
        assert page.evaluate("uid => nestEdges(sidebarSessions().filter(s => s.uid !== uid)).nested.size", leaf) == 0
        assert json.loads(document.read_text())["sessions"][worker] == {
            "nest_parent": {"source": "codex", "sid": "rewind-two", "binding": {"kind": "local"}},
            "nest_initialized": True,
        }
        open_item_menu(page, worker)
        page.locator('#item-menu [data-act="detach"]').click()
        page.wait_for_function("uid => !S.sessions.find(s => s.uid === uid).nest_parent", arg=worker)
        page.reload(wait_until="networkidle")
        page.wait_for_function("S.sessions.length === 4")
        assert session_depth(page, worker) == 0
        assert not errors, errors
        context.close()
    # A server restart must not restore a relation from an old startup record.
    with isolated_server(data, binary, state_dir=state) as (base, opener):
        rows = get_json(opener, base, "/api/sessions")["sessions"]
        row = next(r for r in rows if r['uid'] == worker)
        assert all(key not in row for key in ('nest_parent', 'spawned_by', 'nest_independent')), row
        context = browser.new_context(viewport={"width": width, "height": 900}, service_workers="block")
        page = context.new_page()
        page.goto(base, wait_until="networkidle")
        choose_toolbar_option(page, "nest", "nested")
        page.wait_for_function("S.sessions.length === 4")
        assert session_depth(page, worker) == 0
        context.close()


def check_rotated_child(browser, binary, root, width, screenshots=None):
    """A verified Codex rollout change keeps the thread's sidebar attachment."""
    data = Corpus(root)
    parent_sid = "c1000000-0000-4000-8000-000000000001"
    child_sid = "c1000000-0000-4000-8000-000000000002"
    data.put(parent_sid, "codex", [
        codex_row("session_meta", {"id": parent_sid, "cwd": "/proj/nest-rotation", "timestamp": stamp("09:00")}),
        dict(codex_message("user", "Rotation parent"), timestamp=stamp("09:01")),
    ], [])
    parent = data.uid(parent_sid)

    def rollout(hour, ordinal=0, base=None):
        key = f"rollout-{hour}"
        suffix = "" if hour == 10 else f"_c2000000-0000-4000-8000-{hour:012d}"
        path = data.paths[parent_sid].parent / f"rollout-2026-09-11T{hour:02d}-00-00-{child_sid}{suffix}.jsonl"
        meta = {"id": child_sid, "cwd": "/proj/nest-rotation", "timestamp": stamp(f"{hour:02d}:00")}
        if base:
            meta["history_base"] = {"thread_id": child_sid, "end_ordinal_exclusive": ordinal,
                                    "end_byte_offset": base.stat().st_size}
        path.write_bytes(encoded(dict(codex_row("session_meta", meta), ordinal=ordinal,
                                      timestamp=meta["timestamp"]))
                         + encoded(dict(codex_message("user", f"Input in rollout {hour}", ordinal + 1),
                                        timestamp=stamp(f"{hour:02d}:01"))))
        data.paths[key] = path
        return data.uid(key), path

    original, original_path = rollout(10)
    state = root / "state"
    state.mkdir(mode=0o700)
    document = state / "session-metadata.json"
    relation = {"source": "codex", "sid": parent_sid}
    saved = {"schema_version": 1, "revision": 1,
             "sessions": {original: {"nest_parent": relation, "nest_initialized": True}}}
    document.write_text(json.dumps(saved))
    document.chmod(0o600)
    with isolated_server(data, binary, state_dir=state) as (base, opener):
        context = browser.new_context(viewport={"width": width, "height": 900}, service_workers="block",
                                      color_scheme="dark" if width < 720 else "light")
        page = context.new_page()
        page.goto(base, wait_until="networkidle")
        choose_toolbar_option(page, "view", "tree")
        choose_toolbar_option(page, "nest", "nested")
        parent_item = page.locator(f'#side .item[data-uid="{parent}"]')
        expect(page.locator(f'#side .item[data-uid="{original}"]')).to_have_attribute("data-depth", "1")

        previous = original
        for hour, ordinal, prefix in ((11, 2, original_path), (12, 0, None)):
            latest, _ = rollout(hour, ordinal, prefix)
            poll(page, (opener, base), f'S.sessions.some(s => s.uid === "{latest}")')
            rows = {row["uid"]: row for row in get_json(opener, base, "/api/sessions")["sessions"]}
            assert rows[original]["continued_in"] == latest, rows[original]
            assert rows[latest].get("nest_parent") == relation, rows[latest]
            assert rows[latest]["relations_top_level"] is False, rows[latest]
            expect(page.locator(f'#side .item[data-uid="{previous}"]')).to_have_count(0)
            previous = latest
            child_item = page.locator(f'#side .item[data-uid="{latest}"]')
            expect(child_item).to_have_attribute("data-depth", "1")

        assert json.loads(document.read_text()) == saved
        compact = get_json(opener, base, "/api/sessions?children=hidden")["sessions"]
        assert [row["uid"] for row in compact] == [parent], compact
        assert compact[0]["child_count"] == 1, compact
        caret = parent_item.locator('.nest-caret')
        caret.click()
        expect(child_item).to_have_count(0)
        caret.click()
        child_item.click()
        opened(page, latest)
        expect(page.locator("#msgs")).to_contain_text("Input in rollout 12")
        to_list(page)
        if screenshots:
            screenshots.mkdir(parents=True, exist_ok=True)
            page.screenshot(path=str(screenshots / f'nest-rotated-child-{width}.png'))

        self_attach = page.request.post(base + "/api/session/nest",
                                        data={"uid": latest, "parent_uid": original})
        assert self_attach.status == 400, self_attach.text()
        cycle = page.request.post(base + "/api/session/nest",
                                  data={"uid": parent, "parent_uid": latest})
        assert cycle.status == 409, cycle.text()
        child_item.click(button="right")
        page.locator('#item-menu [data-act="detach"]').click()
        expect(child_item).to_have_attribute("data-depth", "0")

        # The newer explicit detach wins when one more rollout appears.
        final, _ = rollout(13)
        page.reload(wait_until="networkidle")
        expect(page.locator(f'#side .item[data-uid="{final}"]')).to_have_attribute("data-depth", "0")
        persisted = json.loads(document.read_text())["sessions"]
        assert persisted[latest] == {"nest_initialized": True}, persisted
        assert persisted[original] == saved["sessions"][original], persisted
        context.close()


def check_detail_parent_sync(browser, binary, root, width, theme, screenshots=None):
    """A fresh detail read repairs a stale catalog even with no SSE notification."""
    data = Corpus(root)
    parent_sid = '11111111-1111-4111-8111-111111111111'
    worker_sid = '22222222-2222-4222-8222-222222222222'
    for sid, title in ((parent_sid, '审查研究方法并复核六个已关闭实验'),
                       (worker_sid, 'M1-E19 独立执行子会话：保留原协议并完成复核')):
        data.put(sid, 'codex', [codex_row('session_meta', {
            'id': sid, 'cwd': '/synthetic/research/review-six-experiments',
            'timestamp': '2026-10-16T15:00:00Z'}),
            codex_message('user', title), codex_message('assistant', 'reply ' + sid)], [])
    state = root / 'state'
    state.mkdir(mode=0o700)
    parent, worker = data.uid(parent_sid), data.uid(worker_sid)
    with isolated_server(data, binary, state_dir=state) as (base, opener):
        stale = get_json(opener, base, '/api/sessions')
        context = browser.new_context(viewport={'width': width, 'height': 900},
                                      service_workers='block', color_scheme=theme)
        # Hold the old list while a separate client initializes the parent.
        # Only ordinary HTTP detail reads can reconcile this page; no invented
        # rows, direct DOM changes or explicit render calls are used.
        context.add_init_script('window.EventSource = undefined')
        page = context.new_page()
        errors = []
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.goto(base, wait_until='networkidle')
        page.wait_for_function('S.sessions.length === 2')
        page.evaluate('uiEventsReady = true')  # Suppress the fallback list timer too.
        page.locator('#nest-toggle').click()

        def item(uid):
            return page.locator(f'#side .item[data-uid="{uid}"]')

        def return_to_list():
            if page.locator('body').evaluate('node => node.classList.contains("mobile-detail")'):
                page.locator('#detail .mobile-back').click()

        def set_parent(value):
            response = context.request.post(base + '/api/session/nest',
                                            data={'uid': worker, 'parent_uid': value})
            assert response.ok, response.text()

        def open_worker():
            item(worker).click()
            expect(page.locator('#msgs')).to_contain_text('reply ' + worker_sid)
            return_to_list()

        set_parent(parent)
        open_worker()
        # The first complete snapshot must repair the list without waiting for SSE.
        expect(item(worker)).to_have_attribute('data-depth', '1')

        # A delayed catalog can put the old row back after the detail cache
        # already learned its parent. The next cached open receives identical
        # detail metadata, but must still reconcile the displayed tree.
        page.route('**/api/sessions*', lambda route: route.fulfill(json=stale), times=1)
        page.evaluate('loadSessions(true)')
        expect(item(worker)).to_have_attribute('data-depth', '0')
        assert page.evaluate('uid => !!cache.get(viewKey(uid, null)).meta.nest_parent', worker)
        item(parent).click()
        expect(page.locator('#msgs')).to_contain_text('reply ' + parent_sid)
        return_to_list()
        open_worker()
        expect(item(worker)).to_have_attribute('data-depth', '1')

        if screenshots:
            screenshots.mkdir(parents=True, exist_ok=True)
            page.screenshot(path=str(screenshots / f'nest-sync-{width}-{theme}.png'))
        # Flat mode shows the worker at depth zero. Its detail still needs a
        # way to identify and open the confirmed parent without changing modes.
        choose_toolbar_option(page, 'nest', 'flat')
        expect(item(worker)).to_have_attribute('data-depth', '0')
        item(worker).click()
        expect(page.locator('#msgs')).to_contain_text('reply ' + worker_sid)
        parent_action = page.locator('#a-nest-parent')
        expect(parent_action).to_have_attribute('aria-label', '上级会话 · 审查研究方法并复核六个已关闭实验')
        page.locator('#a-more').click()
        if screenshots:
            page.screenshot(path=str(screenshots / f'nest-parent-{width}-{theme}.png'))
        parent_action.click()
        expect(page.locator('#msgs')).to_contain_text('reply ' + parent_sid)
        expect(page.locator('#a-nest-parent')).to_have_count(0)
        assert page.evaluate('!S.nest && S.childMode === "shown"')
        return_to_list()
        choose_toolbar_option(page, 'nest', 'nested')
        expect(item(worker)).to_have_attribute('data-depth', '1')
        # User folds and an explicit detach remain authoritative.
        item(parent).locator('.nest-caret').click()
        expect(item(worker)).to_have_count(0)
        item(parent).locator('.nest-caret').click()
        expect(item(worker)).to_have_attribute('data-depth', '1')
        set_parent(None)
        item(parent).click()
        return_to_list()
        open_worker()
        expect(item(worker)).to_have_attribute('data-depth', '0')
        expect(page.locator('#a-nest-parent')).to_have_count(0)
        saved = json.loads((state / 'session-metadata.json').read_text())['sessions'][worker]
        assert saved == {'nest_initialized': True}, saved
        assert not errors, errors
        context.close()
    print(f'PASS detail parent sync: full snapshot, unchanged delta, fold/detach, {width}px {theme}', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="sessiondock-nest-tree-") as directory:
        root = Path(directory)
        data = corpus(root)
        with isolated_server(data, args.binary, state_dir=root / "state") as (base, opener), \
                sync_playwright() as playwright:
            server = (opener, base)
            listed = {row["sid"]: row for row in get_json(opener, base, "/api/sessions")["sessions"]}
            uid = {"a": listed["nest-root-a"]["uid"], "b": listed["nest-child-b"]["uid"],
                   "c": listed["nest-grandchild-c"]["uid"], "d": listed["nest-orphan-d"]["uid"],
                   "e": listed["nest-alone-e"]["uid"], "new": data.uid("nest-new")}
            assert all('spawned_by' not in r and 'nest_independent' not in r for r in listed.values()), listed
            # The backend publishes the fields the tree is built from.
            assert {sid: row.get("nest_parent") for sid, row in listed.items() if row.get("nest_parent")} == {
                sid: parent for sid, parent in SPAWNED.items() if sid != "nest-new"}, listed
            assert {a["id"]: a["active"] for a in listed["nest-root-a"]["agent_items"]} == {"x": True, "y": False}, listed
            launch = {"headless": True}
            if os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
                launch["executable_path"] = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE"]
            browser = playwright.chromium.launch(**launch)
            try:
                for width in (1400, 390):
                    for theme in ('light', 'dark'):
                        check_detail_parent_sync(browser, args.binary,
                            root / f'detail-sync-{width}-{theme}', width, theme, args.screenshots)
                for width, height in ((1400, 900), (390, 760)):
                    context = browser.new_context(viewport={"width": width, "height": height},
                                                  service_workers="block",
                                                  color_scheme="dark" if width < 720 else "light")
                    page = context.new_page()
                    errors, failed = [], []
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    # Watch streams and stale message deltas are aborted by the
                    # page itself when selection or navigation changes.
                    page.on("requestfailed", lambda request: failed.append((request.url, request.failure))
                            if "/api/watch?" not in request.url and request.failure != "net::ERR_ABORTED" else None)
                    page.goto(base, wait_until="networkidle")
                    # These checks start with the full inventory grouped by
                    # project. Fresh profiles start in the collapsed timeline.
                    choose_toolbar_option(page, "view", "tree")
                    choose_toolbar_option(page, "nest", "flat")
                    page.wait_for_function("S.sessions.length === 5")
                    check_page(page, uid, data, server, width)
                    assert not errors, errors
                    assert not failed, failed
                    context.close()
                    check_hidden_spawner(browser, args.binary, root / f"rewind-{width}", width)
                    check_rotated_child(browser, args.binary, root / f"rotation-{width}", width, args.screenshots)
            finally:
                browser.close()
    print("PASS nest tree browser: tree/order/carets/marks from the backend's nest_parent, active and continued_in, "
          "hidden continued-in parent, hidden rewind spawner, in-place refresh, detach/reload/restart/attach, desktop + 390px", flush=True)


if __name__ == "__main__":
    main()
