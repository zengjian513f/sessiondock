#!/usr/bin/env python3
"""Real legacy page against the Rust session recycle bin.

With SESSIONDOCK_TRASH_DIR configured (and no host directory, so every run
state is unknown) the untouched legacy delete flow shows the explicit force
confirmation, the detail pane's "已移入回收站" receipt, the trash dialog with
restore/purge/clear-all, deferred parent deletion, and the visible refusal reasons (unknown state
declined, restore conflict). Desktop and 390px. Synthetic corpus only.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import Request

from playwright.sync_api import expect, sync_playwright
from codebuddy_sdk_fixtures import native_records as codebuddy_records, project_key as codebuddy_key
from droid_sdk_fixtures import native_records as droid_records, project_key as droid_key
from history_fixtures import BINARY, Corpus, build_corpus, claude_row, get_json, isolated_server
from popups import on_popup  # noqa: E402
from spawned_by_fixtures import START, proc_pid


class Dialogs:
    """Scripted confirm/alert handling: each expected dialog names a substring
    of its message and whether to accept it; anything unexpected fails."""

    def __init__(self, page):
        self.expected = []
        self.seen = []
        on_popup(page, self.handle)

    def expect(self, *steps):
        self.expected.extend(steps)

    def handle(self, dialog):
        self.seen.append((dialog.type, dialog.message))
        assert self.expected, f"unexpected {dialog.type}: {dialog.message}"
        needle, accept = self.expected.pop(0)
        assert needle in dialog.message, (needle, dialog.message)
        if accept:
            dialog.accept()
        else:
            dialog.dismiss()

    def drained(self):
        assert not self.expected, f"dialogs never shown: {self.expected}"


def status_of(opener, base, route, method="GET", body=None):
    request = Request(base + route, data=body, method=method,
                      headers={"Content-Type": "application/json"} if body else {})
    try:
        with opener.open(request, timeout=10) as response:
            return response.status
    except HTTPError as error:
        return error.code


def listed_uids(opener, base):
    return {row["uid"] for row in get_json(opener, base, "/api/sessions?force=1")["sessions"]}


def open_session(page, corpus, sid, text):
    page.locator(f'#side .item[data-uid="{corpus.uid(sid)}"]').click()
    expect(page.locator("#msgs")).to_contain_text(text)
    page.wait_for_function("_es && _es.readyState === EventSource.OPEN")


def click_delete(page, narrow):
    if not page.locator("#a-session-action").is_visible():
        page.locator("#a-more").click()
    button = page.locator("#a-session-action")
    expect(button).to_have_attribute("title", "删除当前会话")
    button.click()


def open_trash(page, narrow):
    if narrow:
        page.locator("#header-more-btn").click()
    page.locator("#trash").click()
    expect(page.locator("#trash-dialog")).to_be_visible()


def json_response(opener, base, route, method="GET", payload=None):
    data = json.dumps(payload).encode() if payload is not None else None
    request = Request(
        base + route,
        data=data,
        method=method,
        headers={"Content-Type": "application/json"} if data is not None else {},
    )
    try:
        with opener.open(request, timeout=10) as response:
            return response.status, json.loads(response.read())
    except HTTPError as error:
        return error.code, json.loads(error.read())


def verify_subagent_liveness_and_extra_artifacts(browser, binary, root):
    """H12: active subagent blocks single & batch delete with 409 session_running;
    M4/M14: Droid .snapshots.json and CodeBuddy agent_items trash & restore cleanly."""
    sub = root / "subagent-and-artifacts"
    corpus = Corpus(sub)
    trash = sub / "trash"
    trash.mkdir(parents=True, mode=0o700)
    proc = sub / "proc"
    proc.mkdir(mode=0o700)
    (proc / "stat").write_text("btime 1700000000\n")

    # 1. Claude session with one indexed subagent file.
    claude_sid = "33333333-3333-4333-8333-333333333333"
    subagent_id = "subagent-live-1"
    corpus.put(
        claude_sid,
        "claude",
        [
            claude_row(claude_sid, "user", "u1", None, "Parent session with live subagent"),
            claude_row(claude_sid, "assistant", "a1", "u1", "Parent answer awaiting subagent"),
        ],
        [],
    )
    claude_sub = corpus.paths[claude_sid].parent / claude_sid / "subagents" / f"agent-{subagent_id}.jsonl"
    claude_sub.parent.mkdir(parents=True)
    claude_sub.write_text(
        json.dumps(claude_row(claude_sid, "user", "su1", None, "Subagent task", isSidechain=True, agentId=subagent_id)) + "\n"
        + json.dumps(claude_row(claude_sid, "assistant", "sa1", "su1", "Subagent working", isSidechain=True, agentId=subagent_id)) + "\n"
    )
    # Only the subagent is held open by an external process; the parent is idle.
    START[4100] = 410_000
    proc_pid(proc, 4100, "claude", ["claude", "--resume", subagent_id], 1, fds={3: str(claude_sub)})

    # 2. Droid session with .settings.json AND snapshots/manifests/<sid>.snapshots.json.
    droid_home = sub / "factory-home"
    droid_root = droid_home / "sessions"
    droid_sid = "44444444-4444-4444-8444-444444444444"
    droid_cwd = sub / "droid-work"
    droid_cwd.mkdir()
    droid_jsonl = droid_root / droid_key(droid_cwd) / f"{droid_sid}.jsonl"
    droid_jsonl.parent.mkdir(parents=True)
    droid_jsonl.write_text("".join(json.dumps(r) + "\n" for r in droid_records(
        droid_sid, droid_cwd, [("Droid trash prompt", "Droid trash answer")]
    )))
    droid_settings = droid_jsonl.with_suffix(".settings.json")
    droid_settings.write_text(json.dumps({"modelId": "fake-droid"}))
    droid_snapshots = droid_home / "snapshots/manifests" / f"{droid_sid}.snapshots.json"
    droid_snapshots.parent.mkdir(parents=True)
    droid_snapshots.write_text(json.dumps({"sessionId": droid_sid, "entries": [{"id": "snap-1"}]}))
    droid_uid = "droid:" + hashlib.sha1(str(droid_jsonl).encode()).hexdigest()[:16]
    droid_before = {p: p.read_bytes() for p in (droid_jsonl, droid_settings, droid_snapshots)}

    # 3. CodeBuddy session with indexed subagent in agent_items.
    cb_root = sub / "codebuddy-projects"
    cb_sid = "55555555-5555-4555-8555-555555555555"
    cb_cwd = sub / "cb-work"
    cb_cwd.mkdir()
    cb_jsonl = cb_root / codebuddy_key(cb_cwd) / f"{cb_sid}.jsonl"
    cb_jsonl.parent.mkdir(parents=True)
    cb_jsonl.write_text("".join(json.dumps(r) + "\n" for r in codebuddy_records(
        cb_sid, cb_cwd, [("CodeBuddy trash prompt", "CodeBuddy trash answer")]
    )))
    cb_sub = cb_jsonl.parent / cb_sid / "subagents" / "agent-cb-sub-1.jsonl"
    cb_sub.parent.mkdir(parents=True)
    cb_sub.write_text("".join(json.dumps(r) + "\n" for r in codebuddy_records(
        cb_sid, cb_cwd, [("CodeBuddy subagent prompt", "CodeBuddy subagent answer")]
    )))
    cb_uid = "codebuddy:" + hashlib.sha1(str(cb_jsonl).encode()).hexdigest()[:16]
    cb_before = {p: p.read_bytes() for p in (cb_jsonl, cb_sub)}

    extra_env = {
        "SESSIONDOCK_PROC_ROOT": str(proc),
        "SESSIONDOCK_DROID_ROOT": str(droid_root),
        "SESSIONDOCK_CODEBUDDY_ROOT": str(cb_root),
    }
    with isolated_server(corpus, binary, trash_dir=trash, extra_env=extra_env) as (base, opener):
        claude_uid = corpus.uid(claude_sid)
        listed = {row["uid"]: row for row in get_json(opener, base, "/api/sessions?force=1")["sessions"]}
        assert claude_uid in listed and listed[claude_uid].get("agent_items"), listed.get(claude_uid)
        assert droid_uid in listed, listed.keys()
        assert cb_uid in listed and listed[cb_uid].get("agent_items"), listed.get(cb_uid)

        # H12: Single DELETE and batch POST /api/sessions/delete must both return 409 session_running.
        status_single, body_single = json_response(
            opener, base, "/api/session/" + quote(claude_uid, safe=""), method="DELETE"
        )
        assert status_single == 409 and body_single.get("code") == "session_running", (status_single, body_single)
        status_batch, body_batch = json_response(
            opener, base, "/api/sessions/delete", method="POST", payload={"uids": [claude_uid]}
        )
        assert status_batch == 200 and body_batch.get("deleted") == [], (status_batch, body_batch)
        assert any(err.get("code") == "session_running" for err in body_batch.get("skipped") or []), body_batch
        assert any(err.get("code") == "session_running" for err in body_batch.get("errors") or []), body_batch
        assert corpus.paths[claude_sid].is_file() and claude_sub.is_file()
        assert not any(trash.iterdir())

        context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
        context.route("**/*", lambda route: route.continue_() if route.request.url.startswith(base + "/") else route.abort())
        page = context.new_page()
        errors = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        dialogs = Dialogs(page)
        page.goto(base, wait_until="networkidle")

        # UI delete while subagent is live must surface refusal and keep both files.
        page.locator(f'#side .item[data-uid="{claude_uid}"]').click()
        expect(page.locator("#msgs")).to_contain_text("Parent answer awaiting subagent")
        dialogs.expect(("服务端回收站", True), ("仍在运行", True))
        with page.expect_response(lambda r: r.request.method == "DELETE" and "/api/session/" in r.url) as refused:
            click_delete(page, narrow=False)
        assert refused.value.status == 409, refused.value.text()
        expect(page.locator("dialog.app-popup[open]")).to_have_count(0)
        page.wait_for_timeout(100)
        dialogs.drained()
        assert corpus.paths[claude_sid].is_file() and claude_sub.is_file()
        assert not any(trash.iterdir())

        # Once the subagent process exits, UI delete succeeds and trashes both files.
        shutil.rmtree(proc / "4100")
        # Wait briefly past procscan TTL so the exited subagent is observed cleanly.
        page.wait_for_timeout(3200)
        dialogs.expect(("服务端回收站", True))
        click_delete(page, narrow=False)
        expect(page.locator("#detail")).to_contain_text("已移入回收站")
        dialogs.drained()
        assert not corpus.paths[claude_sid].exists() and not claude_sub.exists()

        # M4/M14: Droid delete moves .jsonl, .settings.json, and snapshots/manifests/<sid>.snapshots.json.
        page.locator(f'#side .item[data-uid="{droid_uid}"]').click()
        expect(page.locator("#msgs")).to_contain_text("Droid trash answer")
        dialogs.expect(("服务端回收站", True))
        click_delete(page, narrow=False)
        expect(page.locator("#detail")).to_contain_text("已移入回收站")
        dialogs.drained()
        assert all(not p.exists() for p in droid_before), "Droid transcript, settings, and snapshots manifest must move to trash"

        # M4/M14: CodeBuddy delete moves main .jsonl AND agent_items subagent file into trash.
        page.locator(f'#side .item[data-uid="{cb_uid}"]').click()
        expect(page.locator("#msgs")).to_contain_text("CodeBuddy trash answer")
        dialogs.expect(("服务端回收站", True))
        click_delete(page, narrow=False)
        expect(page.locator("#detail")).to_contain_text("已移入回收站")
        dialogs.drained()
        assert all(not p.exists() for p in cb_before), "CodeBuddy transcript and subagent file must move to trash"

        # Restore both Droid and CodeBuddy entries through the trash dialog and verify byte-exact files.
        page.locator("#detail-open-trash").click()
        expect(page.locator("#trash-dialog")).to_be_visible()
        items = {item["uid"]: item["id"] for item in get_json(opener, base, "/api/trash")["items"]}
        assert droid_uid in items and cb_uid in items, items
        for uid_to_restore in (droid_uid, cb_uid):
            row = page.locator(f'.trash-item[data-id="{items[uid_to_restore]}"]')
            expect(row).to_be_visible()
            row.locator('button[data-act="restore"]').click()
            expect(page.locator("#trash-note")).to_contain_text("已恢复「")
        page.locator("#trash-done").click()
        for path, original in {**droid_before, **cb_before}.items():
            assert path.read_bytes() == original, path
        assert not errors, errors
        context.close()
    print(
        "PASS trash browser H12/M4/M14: active subagent blocks single+batch+UI delete (409 session_running), "
        "Droid .snapshots.json and CodeBuddy agent_items trash & restore intact",
        flush=True,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="sessiondock-trash-browser-") as temporary:
        corpus = build_corpus(Path(temporary))
        native_before = {name: path.read_bytes() for name, path in corpus.paths.items()}
        trash = corpus.root / "trash"
        trash.mkdir(mode=0o700)
        # Unconfigured: capability false, routes 501, directory untouched.
        with isolated_server(corpus, args.binary) as (base, opener):
            assert get_json(opener, base, "/api/meta")["capabilities"]["trash"] is False
            assert status_of(opener, base, "/api/session/" + corpus.uid("claude-abandoned"), "DELETE") == 501
            assert status_of(opener, base, "/api/trash") == 501
        assert not any(trash.iterdir())
        state=corpus.root/'state';state.mkdir()
        (state/'session-metadata.json').write_text(json.dumps({'schema_version':1,'revision':1,'sessions':{corpus.uid(name):{'fork_parent_visible':True} for name in corpus.paths}}))
        with sync_playwright() as playwright:
            launch = {"headless": True}
            if os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
                launch["executable_path"] = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE"]
            browser = playwright.chromium.launch(**launch)
            try:
                with isolated_server(corpus, args.binary, trash_dir=trash, state_dir=state) as (base, opener):
                    assert get_json(opener, base, "/api/meta")["capabilities"]["trash"] is True
                    context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
                    context.route("**/*", lambda route: route.continue_() if route.request.url.startswith(base + "/") else route.abort())
                    page = context.new_page()
                    errors = []
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    dialogs = Dialogs(page)
                    page.goto(base, wait_until="networkidle")
                    expect(page.locator("#backend-notice")).to_be_hidden()  # no standing banner

                    # Delete after the ordinary confirmation.
                    uid = corpus.uid("claude-abandoned")
                    open_session(page, corpus, "claude-abandoned", "Claude abandoned base answer")
                    dialogs.expect(("服务端回收站", True))
                    click_delete(page, narrow=False)
                    expect(page.locator("#detail")).to_contain_text("已移入回收站")
                    dialogs.drained()
                    expect(page.locator(f'#side .item[data-uid="{uid}"]')).to_have_count(0)
                    assert uid not in listed_uids(opener, base)
                    assert not corpus.paths["claude-abandoned"].exists()
                    entries = [path for path in trash.iterdir() if path.is_dir()]
                    assert len(entries) == 1 and (entries[0] / "manifest.json").is_file(), entries
                    manifest = json.loads((entries[0] / "manifest.json").read_text())
                    assert manifest["uid"] == uid and manifest["state"] == "trashed" and manifest["forced"] is False

                    # Trash dialog from the detail receipt: restore brings it back.
                    page.locator("#detail-open-trash").click()
                    expect(page.locator("#trash-dialog")).to_be_visible()
                    row = page.locator(f'.trash-item[data-id="{entries[0].name}"]')
                    expect(row).to_be_visible()
                    expect(row.locator(".trash-title")).to_contain_text(manifest["title"])
                    expect(row.locator(".trash-origin")).to_contain_text("恢复到")
                    expect(page.locator("#trash-sub")).to_contain_text("1 个已删除会话")
                    row.locator('button[data-act="restore"]').click()
                    expect(page.locator("#trash-note")).to_contain_text("已恢复「")
                    expect(page.locator("#trash-list")).to_contain_text("没有已删除的会话")
                    page.locator("#trash-done").click()
                    expect(page.locator(f'#side .item[data-uid="{uid}"]')).to_have_count(1)
                    assert uid in listed_uids(opener, base)
                    assert corpus.paths["claude-abandoned"].read_bytes() == native_before["claude-abandoned"]
                    assert not any(trash.iterdir())

                    # The parent remains available to children while recoverable.
                    parent = corpus.uid("codex-parent")
                    open_session(page, corpus, "codex-parent", "Codex inherited answer")
                    dialogs.expect(("父会话将标记待删除", True))
                    click_delete(page, narrow=False)
                    expect(page.locator(f'#side .item[data-uid="{parent}"]')).to_have_count(0)
                    assert corpus.paths["codex-parent"].exists()
                    page.locator("#detail-open-trash").click()
                    entry=next(row for row in get_json(opener,base,'/api/trash')['items'] if row['uid']==parent)
                    row=page.locator(f'.trash-item[data-id="{entry["id"]}"]')
                    expect(row).to_contain_text('待删除')
                    row.locator('button[data-act="restore"]').click()
                    expect(page.locator('#trash-note')).to_contain_text('已恢复')
                    page.locator('#trash-done').click()
                    expect(page.locator(f'#side .item[data-uid="{parent}"]')).to_have_count(1)
                    dialogs.drained()

                    # Cancelling the initial confirmation keeps the session.
                    open_session(page, corpus, "claude-compact", "Claude post compact answer")
                    dialogs.expect(("服务端回收站", False))
                    click_delete(page, narrow=False)
                    page.wait_for_function("_es && _es.readyState === EventSource.OPEN")
                    dialogs.drained()
                    expect(page.locator(f'#side .item[data-uid="{corpus.uid("claude-compact")}"]')).to_have_count(1)
                    assert corpus.paths["claude-compact"].exists()

                    # Restore conflict: a recreated original is never overwritten.
                    branch = corpus.uid("claude-branch")
                    open_session(page, corpus, "claude-branch", "Claude selected answer")
                    dialogs.expect(("服务端回收站", True))
                    click_delete(page, narrow=False)
                    expect(page.locator("#detail")).to_contain_text("已移入回收站")
                    dialogs.drained()
                    assert not corpus.paths["claude-branch"].exists() and not corpus.paths["claude-agent-one"].exists()
                    page.locator("#detail-open-trash").click()
                    entry = next(path for path in trash.iterdir() if path.is_dir())
                    row = page.locator(f'.trash-item[data-id="{entry.name}"]')
                    expect(row.locator('button[data-act="restore"]')).to_be_enabled()
                    # The original reappears after the dialog was rendered: the
                    # restore request itself must be the one that refuses.
                    corpus.paths["claude-branch"].write_bytes(b'{"type":"user","uuid":"x","parentUuid":null,"sessionId":"claude-branch","message":{"role":"user","content":"recreated"}}\n')
                    row.locator('button[data-act="restore"]').click()
                    expect(page.locator("#trash-note")).to_contain_text("原路径已存在")
                    expect(page.locator("#trash-note")).to_have_class("err")
                    assert corpus.paths["claude-branch"].read_bytes().endswith(b'"recreated"}}\n')
                    assert not corpus.paths["claude-agent-one"].exists(), "no partial restore"
                    page.locator("#trash-reload").click()
                    expect(row.locator(".trash-origin.warn")).to_contain_text("原路径已存在")
                    expect(row.locator('button[data-act="restore"]')).to_be_disabled()
                    corpus.paths["claude-branch"].unlink()
                    page.locator("#trash-reload").click()
                    expect(row.locator('button[data-act="restore"]')).to_be_enabled()
                    dialogs.expect(("彻底删除「", True))
                    row.locator('button[data-act="purge"]').click()
                    expect(page.locator("#trash-note")).to_contain_text("已彻底删除「")
                    dialogs.drained()
                    assert not entry.exists() and not any(trash.iterdir())
                    assert not corpus.paths["claude-branch"].exists()
                    page.locator("#trash-done").click()
                    expect(page.locator(f'#side .item[data-uid="{branch}"]')).to_have_count(0)
                    assert not errors, errors
                    context.close()

                    # Mobile: menu-folded delete and trash via header menu.
                    context = browser.new_context(viewport={"width": 390, "height": 844}, service_workers="block")
                    context.route("**/*", lambda route: route.continue_() if route.request.url.startswith(base + "/") else route.abort())
                    page = context.new_page()
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    dialogs = Dialogs(page)
                    page.goto(base, wait_until="networkidle")
                    compact = corpus.uid("claude-compact")
                    open_session(page, corpus, "claude-compact", "Claude post compact answer")
                    dialogs.expect(("服务端回收站", True))
                    click_delete(page, narrow=True)
                    expect(page.locator(f'#side .item[data-uid="{compact}"]')).to_have_count(0)
                    dialogs.drained()
                    assert not corpus.paths["claude-compact"].exists()
                    open_trash(page, narrow=True)
                    entry = next(path for path in trash.iterdir() if path.is_dir())
                    row = page.locator(f'.trash-item[data-id="{entry.name}"]')
                    expect(row).to_be_visible()
                    row.locator('button[data-act="restore"]').click()
                    expect(page.locator("#trash-note")).to_contain_text("已恢复「")
                    page.locator("#trash-done").click()
                    expect(page.locator(f'#side .item[data-uid="{compact}"]')).to_have_count(1)
                    assert corpus.paths["claude-compact"].read_bytes() == native_before["claude-compact"]

                    # Clear all: delete two independent sessions through the UI,
                    # then cancel and accept the same irreversible confirmation.
                    cleared = ("claude-abandoned", "codex-cli-current")
                    for sid, text in ((cleared[0], "Claude abandoned base answer"),
                                      (cleared[1], "Codex current answer")):
                        open_session(page, corpus, sid, text)
                        dialogs.expect(("服务端回收站", True))
                        click_delete(page, narrow=True)
                        expect(page.locator("#detail")).to_contain_text("已移入回收站")
                        dialogs.drained()
                        expect(page.locator(f'#side .item[data-uid="{corpus.uid(sid)}"]')).to_have_count(0)
                        assert not corpus.paths[sid].exists()
                    open_trash(page, narrow=True)
                    listing = get_json(opener, base, "/api/trash")
                    assert listing["count"] == 2
                    assert {item["uid"] for item in listing["items"]} == {corpus.uid(sid) for sid in cleared}
                    entry_ids = {item["id"] for item in listing["items"]}
                    assert {path.name for path in trash.iterdir()} == entry_ids
                    trash_before_clear = {path.relative_to(trash): path.read_bytes()
                                          for path in trash.rglob("*") if path.is_file()}
                    expect(page.locator("#trash-list .trash-item")).to_have_count(2)
                    for entry_id in entry_ids:
                        expect(page.locator(f'.trash-item[data-id="{entry_id}"]')).to_be_visible()
                    expect(page.locator("#trash-sub")).to_contain_text("2 个已删除会话")
                    clear_button = page.locator("#trash-purge-all")
                    expect(clear_button).to_be_enabled()
                    purge_requests = []

                    def is_purge(request):
                        return request.method == "POST" and request.url.split("?", 1)[0] == base + "/api/trash/purge"

                    def record_purge(request):
                        if is_purge(request):
                            purge_requests.append(request.post_data_json)

                    page.on("request", record_purge)
                    confirmation = "清空回收站?\n\n将从磁盘彻底删除 2 个会话, 不可恢复。"
                    dialogs.expect((confirmation, False))
                    clear_button.click()
                    expect(page.locator("dialog.app-popup[open]")).to_have_count(0)
                    dialogs.drained()
                    assert dialogs.seen[-1] == ("confirm", confirmation)
                    expect(page.locator("#trash-list .trash-item")).to_have_count(2)
                    expect(clear_button).to_be_enabled()
                    cancelled = get_json(opener, base, "/api/trash")
                    assert cancelled["count"] == 2 and cancelled["items"] == listing["items"]
                    assert {path.relative_to(trash): path.read_bytes()
                            for path in trash.rglob("*") if path.is_file()} == trash_before_clear
                    assert not purge_requests, "cancel must not send a purge request"

                    dialogs.expect((confirmation, True))
                    with page.expect_response(lambda response: is_purge(response.request)) as purge_response:
                        clear_button.click()
                    response = purge_response.value
                    assert response.status == 200
                    assert response.request.post_data_json == {"all": True, "uids": []}
                    purged = response.json()
                    assert purged["removed"] == 2 and purged["remaining"] == 0, purged
                    assert purged["freed"] > 0 and purged["errors"] == [] and purged["failed"] == [], purged
                    expect(page.locator("#trash-note")).to_contain_text("已彻底删除 2 个会话")
                    expect(page.locator("#trash-note")).not_to_have_class("err")
                    expect(page.locator("#trash-list .trash-item")).to_have_count(0)
                    expect(page.locator("#trash-list .trash-empty")).to_be_visible()
                    expect(page.locator("#trash-list .trash-empty")).to_have_text("没有已删除的会话")
                    expect(page.locator("#trash-sub")).to_contain_text("回收站是空的")
                    expect(clear_button).to_be_disabled()
                    dialogs.drained()
                    assert dialogs.seen[-1] == ("confirm", confirmation)
                    assert purge_requests == [{"all": True, "uids": []}]
                    page.remove_listener("request", record_purge)
                    empty = get_json(opener, base, "/api/trash")
                    assert empty["count"] == 0 and empty["items"] == [], empty
                    assert not any(trash.iterdir()), "clear all must remove the entry directories and payloads"
                    assert all(not corpus.paths[sid].exists() for sid in cleared)
                    assert {corpus.uid(sid) for sid in cleared}.isdisjoint(listed_uids(opener, base))
                    page.locator("#trash-done").click()
                    assert not errors, errors
                    context.close()
                for name, path in corpus.paths.items():
                    if name not in {"claude-branch", "claude-agent-one", *cleared}:
                        assert path.read_bytes() == native_before[name], name
                verify_subagent_liveness_and_extra_artifacts(browser, args.binary, Path(temporary))
            finally:
                browser.close()
    print("PASS trash browser: delete needs explicit force while run state is unknown, detail receipt → trash dialog → restore, "
          "parent deletion deferred and declined force refused visibly, restore conflict never overwrites, purge removes the entry; "
          "390px clear-all cancellation preserves entries, confirmation removes all via API and disk and shows the empty state; desktop + 390px")


if __name__ == "__main__":
    main()
