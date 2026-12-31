#!/usr/bin/env python3
"""CodeBuddy native SDK browser contract, using a private fake CLI only.

Requires an already built SessionDock binary. This suite never builds Rust,
calls a real provider or reads a real CLI home. The peer reproduces the
CodeBuddy 2.175.0 protocol facts recorded in docs/codebuddy-sdk.md: history
replay after `initialize`, a CLI-minted user echo uuid and `allowed`-style
permission answers.
"""
from __future__ import annotations

from sdk_usage_fixtures import refresh_native_sdk_models, select_sdk_model

import argparse
import json
from pathlib import Path
from urllib.parse import quote
import tempfile
import time
import uuid

from codebuddy_sdk_fixtures import SECRET, CodebuddyFixture, native_uid, project_key
from claude_sdk_browser import post, receipt, snapshot, wait_snapshot, open_sdk, send
from sdk_send_gesture_fixtures import click_native_steer
from history_fixtures import BINARY


def user_prompts(fixture, text):
    return [frame for frame in fixture.frames("user") if frame["message"]["content"] == text]


def browser_check(fixture, base, screenshots, browser):
    from playwright.sync_api import expect

    def capture(page, name):
        if screenshots:
            screenshots.mkdir(parents=True, exist_ok=True)
            page.screenshot(path=str(screenshots / name), full_page=True)

    context = browser.new_context(viewport={"width": 1280, "height": 900}, color_scheme="light", service_workers="block")
    try:
        page = context.new_page()
        errors, turns, settings = [], [], []
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.on("request", lambda request: turns.append(request.post_data_json)
                if request.method == "POST" and "/api/native-sdk/turn" in request.url else None)
        page.on("request", lambda request: settings.append(request.post_data_json)
                if request.method == "POST" and "/api/native-sdk/settings" in request.url else None)
        page.goto(base, wait_until="networkidle")

        # The seeded native transcript is listed as a CodeBuddy session from the read model.
        row = page.locator(f'#side .item[data-uid="{fixture.uid}"]')
        expect(row).to_be_visible()
        expect(row).to_contain_text("earlier synthetic CodeBuddy prompt")
        # A CLI installed or repaired after the node started shows up in the live node capability
        # (term/list) but never in the startup snapshot. SDK availability, the SDK model catalog
        # and its effort choices must follow the live value.
        page.evaluate("SessionDockCapabilities.config.native_sdks.codebuddy = false")
        assert page.evaluate("SessionDockCapabilities.config.native_sdks.codebuddy") is False
        assert page.evaluate("T.native_sdks.codebuddy") is True
        catalog_requests = []
        page.on("request", lambda r: catalog_requests.append(r.url) if "/api/native-sdk/models" in r.url or "/api/term/models" in r.url else None)
        page.locator("#new-session:visible, #header-more-btn:visible").first.click()
        if not page.locator("#new-session-dialog").is_visible():
            page.locator("#new-session").click()
        page.locator('#new-session-form label:has(input[name="new-source"][value="codebuddy"])').click()
        page.wait_for_function("() => document.querySelector('#new-model-label')?.textContent?.trim() && !/读取模型/.test(document.querySelector('#new-model-label').textContent)")
        assert any("/api/native-sdk/models" in url for url in catalog_requests), catalog_requests
        assert not any("/api/term/models?source=codebuddy" in url for url in catalog_requests), catalog_requests
        page.locator("#new-model").click()
        page.locator("#new-model-options [role=option]", has_text="Synthetic Buddy 2").first.click()
        expect(page.locator("#new-effort")).to_be_enabled()
        assert "high" in page.locator("#new-effort option").all_inner_texts()
        page.keyboard.press("Escape")
        expect(page.locator("#new-session-dialog")).to_be_hidden()
        # The SDK model catalog probe above may spawn its own short-lived CLI; only the session start is checked.
        spawned = len(fixture.frames("spawn"))
        open_sdk(page, fixture, expect)
        assert len(fixture.frames("spawn")) == spawned + 1
        spawn = fixture.frames("spawn")[-1]
        assert spawn["args"][spawn["args"].index("--resume") + 1] == fixture.sid, spawn
        # History shown from the read model; the replayed stdout history must not be projected live.
        expect(page.locator(".sdk-history")).to_contain_text("earlier synthetic CodeBuddy answer")
        quiet = wait_snapshot(page, fixture.uid, lambda raw: raw.get("capabilities") is not None)["raw"]
        assert quiet["items"] == [] and not quiet["running"], quiet
        assert quiet["capabilities"]["rename"] is False and quiet["capabilities"]["fork"] is True and quiet["capabilities"]["revert"] is True
        assert SECRET not in json.dumps(quiet), "initialize account token leaked into the snapshot"

        # Choices apply immediately, without a model prompt.
        refresh_native_sdk_models(page, screenshots / 'codebuddy-model-refresh.png' if screenshots else None)
        select_sdk_model(page, "fake-buddy-2")
        expect(page.locator("#sdk-model")).to_be_enabled()
        page.locator("#sdk-effort").select_option("high")
        expect(page.locator("#sdk-send")).to_be_enabled()
        assert not fixture.frames("user"), "selection submitted a native user message"
        controls = [frame["request"] for frame in fixture.frames("control_request")]
        assert any(r.get("subtype") == "set_model" and r["model"] == "fake-buddy-2" and r["session_id"] == fixture.sid for r in controls)
        assert any(r.get("subtype") == "set_config" and r["config"] == {"reasoningEffort": "high"} for r in controls)

        send(page, "hello from browser")
        expect(page.locator(".sdk-live")).to_contain_text("CodeBuddy synthetic final hello from browser")
        final = wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])
        assert final["raw"]["session_id"] == fixture.sid
        ids = [item["id"] for item in final["raw"]["items"]]
        assert len(ids) == len(set(ids)), ids
        users = [item for item in final["raw"]["items"] if item["role"] == "user"]
        assert len(users) == 1 and users[0]["native_echo"] is True, users
        assert users[0]["native_id"] != users[0]["id"], "echo must carry the CLI-minted identity"
        assert len(user_prompts(fixture, "hello from browser")) == 1
        # History (read model) and live projection meet at the CLI-minted identity: one bubble each.
        expect(page.locator(".native-sdk-pane").get_by_text("hello from browser", exact=True)).to_have_count(1)
        expect(page.locator(".native-sdk-pane").get_by_text("CodeBuddy synthetic final hello from browser", exact=True)).to_have_count(1)
        post(page, "turn", turns[-1])
        assert len(user_prompts(fixture, "hello from browser")) == 1, "retried request was sent twice"
        usage = final["raw"]["usage"]
        assert usage["tokens"]["input"] == 100 and usage["tokens"]["output"] == 20, usage
        assert SECRET not in json.dumps(final), "account token leaked"
        capture(page, "codebuddy-sdk-wide-light.png")

        # Only the selected root shell can grant access to the native output window.
        send(page, "start native background")
        raw = wait_snapshot(page, fixture.uid, lambda raw: not raw["running"] and bool(raw["background_commands"]))["raw"]
        assert raw["background_commands"] == [{"task": "buddy-shell", "command": "printf synthetic buddy",
                                                "description": "Synthetic Buddy command", "output_available": True}], raw
        requested = {"uid": fixture.uid, "task": "buddy-shell"}
        assert post(page, "background_output", requested)["raw"]["output"] == ""
        footer = page.locator('#sdk-composer .sdk-status-row')
        footer.get_by_role('button', name='后台任务 1', exact=True).click()
        dialog = page.get_by_role('dialog', name='后台输出')
        expect(dialog.get_by_role('status')).to_have_text('暂时没有输出')
        capture(page, "codebuddy-background-empty.png")
        assert post(page, "background_output", {**requested, "task": "buddy-child-shell"})["raw"] is None
        (fixture.background_logs / "buddy-shell.stdout.log").write_text("first Buddy log\n")
        assert post(page, "background_output", requested)["raw"]["output"] == "first Buddy log\n"
        (fixture.background_logs / "buddy-shell.stdout.log").write_text("early-no-longer-visible" + "x" * 65536 + "\nBuddy tail line")
        (fixture.background_logs / "buddy-shell.stderr.log").write_text("Buddy error line")
        last = post(page, "background_output", requested)["raw"]
        assert last["clipped"] and "early-no-longer-visible" not in last["output"], last
        assert "Buddy tail line" in last["output"] and "Buddy error line" in last["output"], last
        assert len(last["output"].encode()) <= 65536
        dialog.get_by_role('button', name='刷新').click()
        expect(dialog.get_by_label('日志输出')).to_contain_text('Buddy tail line')
        capture(page, "codebuddy-background-output.png")
        dialog.get_by_role('button', name='关闭').click()

        # Native durable timers refresh on the same session without a CLI prompt.
        schedules = fixture.cwd / ".codebuddy" / "scheduled_tasks.json"
        schedules.parent.mkdir()
        timer = {"sessionId": fixture.sid, "id": "owned-cron", "cron": "*/10 * * * *",
                 "prompt": "CodeBuddy durable reminder", "createdAt": 1790000000000}
        schedules.write_text(json.dumps({"tasks": [timer, {**timer, "id": "unbound", "sessionId": None},
            {**timer, "id": "foreign", "sessionId": str(uuid.uuid4())},
            {**timer, "id": "assigned", "agentId": "different-agent"},
            {**timer, "id": "disabled", "enabled": False}]}))
        history = base + '/api/messages/' + quote(fixture.uid, safe='')
        durable = page.request.get(history).json()["meta"]["background_timers"]
        assert [entry["task"] for entry in durable] == ["owned-cron"], durable
        assert durable[0]["schedule"] == "*/10 * * * *" and durable[0]["created_at"].startswith("2026-")
        footer.get_by_role('button', name='后台任务 2', exact=True).click()
        expect(footer.get_by_role('dialog', name='后台任务')).to_contain_text('CodeBuddy durable reminder')
        capture(page, "codebuddy-background-reminder.png")
        page.keyboard.press('Escape')
        schedules.write_text('{"tasks":[]}')
        assert not page.request.get(history).json()["meta"].get("background_timers")

        send(page, "finish native background")
        wait_snapshot(page, fixture.uid, lambda raw: not raw["running"] and not raw["background_commands"])
        assert post(page, "background_output", requested)["raw"] is None

        # Native Agent init frames carry child SIDs in the parent's stdout.
        send(page, "run subagents")
        expect(page.locator(".sdk-live")).to_contain_text("CodeBuddy synthetic final run subagents")
        raw = wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])["raw"]
        assert raw["session_id"] == fixture.sid and raw["last_turn"]["status"] == "completed", raw
        assert raw["model"] == "fake-buddy-2" and raw["settings"]["permission_mode"] != "synthetic-child-mode", raw
        assert raw["error"] is None and raw["runtime_error"] is None and not raw["requests"], raw
        expect(page.locator(".native-sdk-pane").get_by_text("synthetic child output", exact=True)).to_have_count(0)
        assert len(user_prompts(fixture, "run subagents")) == 1
        assert len(fixture.frames("spawn")) == spawned + 1

        caret = row.locator(".nest-caret")
        expect(caret).to_have_attribute("aria-expanded", "false")
        caret.click()
        side = page.locator(f'#side .item.agent[data-owner="{fixture.uid}"]')
        expect(side).to_have_count(3, timeout=15000)
        page.locator("#a-view-switch").click()
        menu = page.locator("#session-view-menu")
        expect(menu.locator('button[data-agent]:not([data-agent=""])')).to_have_count(3)
        first = menu.get_by_role("menuitem").filter(has_text="Synthetic experiment 1")
        agent = first.get_attribute("data-agent")
        assert agent
        first.click()
        messages = page.locator("#msgs")
        expect(messages.get_by_text("Synthetic experiment 1", exact=True)).to_be_visible()
        expect(messages.get_by_text("Synthetic experiment 2 progress", exact=True)).to_have_count(0)
        expect(page.locator("#sdk-input:visible, #composer textarea:visible:enabled")).to_have_count(0)
        expect(page.locator("#cinput")).to_be_disabled()
        expect(page.locator("#csend")).to_be_disabled()
        for selector in (".turn-toolbar", ".group-preview"):
            toggle = messages.locator(f"{selector} .fold-toggle[aria-expanded=false]:visible")
            if toggle.count():
                toggle.first.click()
        expect(messages.get_by_text("Synthetic experiment 1 progress", exact=True)).to_be_visible()
        expect(messages.get_by_text("notes-1.md")).to_be_visible()
        expect(messages.get_by_text("Synthetic experiment 1 tool output", exact=True)).to_be_visible()
        status = page.locator('#conversation-status .sdk-status')
        expect(status.locator('[role=status]')).to_have_text('只读子会话')
        expect(page.locator('#dlive')).to_be_hidden()
        status.click()
        details = page.locator('#conversation-status-menu:popover-open')
        expect(details).to_contain_text('最近记录')
        expect(details).to_contain_text('CodeBuddy 子代理由主会话管理')
        capture(page, "codebuddy-subagent-status-wide-light.png")
        page.keyboard.press('Escape')
        capture(page, "codebuddy-subagent-wide-light.png")

        child = fixture.path.with_suffix("") / "subagents" / f"agent-{agent}.jsonl"
        with child.open("a") as stream:
            stream.write(json.dumps({"type": "message", "role": "assistant", "id": "child-final",
                                     "timestamp": int(time.time() * 1000),
                                     "content": [{"type": "output_text", "text": "First experiment finished"}]}) + "\n")
        expect(messages.get_by_text("First experiment finished", exact=True)).to_be_visible()
        side.filter(has_text="Synthetic experiment 2").click()
        expect(messages.get_by_text("Synthetic experiment 2", exact=True)).to_be_visible()
        expect(messages.get_by_text("First experiment finished", exact=True)).to_have_count(0)
        page.locator("#a-view-switch").click()
        menu.locator('button[data-agent=""]').click()
        expect(page.locator("#sdk-send")).to_be_enabled()
        expect(page.locator(".native-sdk-pane").get_by_text("First experiment finished", exact=True)).to_have_count(0)
        assert len(fixture.frames("spawn")) == spawned + 1

        reveal_mode = page.locator("#native-sdk-permission_mode")
        if not reveal_mode.is_visible():
            page.locator("#sdk-more, [data-sdk-more]").first.click()
        reveal_mode.select_option("plan")
        wait_snapshot(page, fixture.uid, lambda raw: raw.get("settings", {}).get("permission_mode") == "plan")
        assert any(r.get("subtype") == "set_permission_mode" and r["mode"] == "plan" and r["session_id"] == fixture.sid
                   for r in (f["request"] for f in fixture.frames("control_request")))

        # The turn continues across a page close; stop uses the native interrupt.
        send(page, "hold")
        expect(page.locator(".sdk-live")).to_contain_text("streaming CodeBuddy progress")
        wait_snapshot(page, fixture.uid, lambda raw: raw["running"])
        original = snapshot(page, fixture.uid)["raw"]["progress"]["request_id"]
        response = click_native_steer(page, "live guidance", screenshots)
        post(page, "steer", response.request.post_data_json)
        expect(page.locator(".sdk-live").get_by_text("live guidance", exact=True)).to_have_count(1)
        send(page, "queued guidance", queue=True)
        queued = page.locator(".sdk-queued").filter(has_text="queued guidance")
        queued.get_by_role("button", name="立即引导", exact=True).click()
        expect(queued).to_have_count(0)
        expect(page.locator(".sdk-live").get_by_text("queued guidance", exact=True)).to_have_count(1)
        assert snapshot(page, fixture.uid)["raw"]["progress"]["request_id"] == original
        assert [f["request"]["content_blocks"][0]["text"] for f in fixture.frames("control_request")
                if f["request"]["subtype"] == "steer"] == ["live guidance", "queued guidance"]
        send(page, "stale guidance")
        failed = page.locator(".sdk-queue").filter(has_text="stale guidance")
        expect(failed).to_contain_text("stale")
        expect(page.locator("#sdk-input")).to_have_value("stale guidance")
        failed.get_by_role("button", name="撤销", exact=True).click()
        expect(failed).to_have_count(0)
        page.locator("#sdk-input").fill("")
        context.close()
        context = browser.new_context(viewport={"width": 390, "height": 844}, color_scheme="dark", service_workers="block")
        page = context.new_page()
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.goto(base, wait_until="networkidle")
        open_sdk(page, fixture, expect)
        assert snapshot(page, fixture.uid)["raw"]["running"] is True
        assert len(fixture.frames("spawn")) == spawned + 1, "reload launched another independent runtime"
        assert len(user_prompts(fixture, "hold")) == 1
        page.locator("#sdk-stop").click()
        expect(page.locator(".sdk-live")).to_contain_text("CodeBuddy interrupted")
        wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])
        assert any(f["request"]["subtype"] == "interrupt" and f["request"]["session_id"] == fixture.sid
                   for f in fixture.frames("control_request"))

        send(page, "approval")
        request = wait_snapshot(page, fixture.uid, lambda raw: bool(raw["requests"]))["raw"]["requests"][0]
        assert request["type"] == "approval" and request["input"]["command"] == "printf synthetic"
        page.reload(wait_until="networkidle")
        open_sdk(page, fixture, expect)
        assert snapshot(page, fixture.uid)["raw"]["requests"][0]["key"] == request["key"]
        post(page, "respond", {"uid": fixture.uid, "key": request["key"], "result": {"behavior": "deny"}})
        expect(page.locator(".sdk-live")).to_contain_text("CodeBuddy synthetic final approval")
        denied = wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])
        tools = [row for row in denied["raw"]["items"] if row["role"] == "tool"]
        assert any(row.get("result", {}).get("error") is True and "denied" in row["result"]["text"] for row in tools), tools
        answers = [f["response"]["response"] for f in fixture.frames("control_response") if "allowed" in f["response"].get("response", {})]
        assert answers[-1]["allowed"] is False and answers[-1]["reason"] and answers[-1]["tool_use_id"], answers

        send(page, "approval")
        request = wait_snapshot(page, fixture.uid, lambda raw: bool(raw["requests"]))["raw"]["requests"][0]
        post(page, "respond", {"uid": fixture.uid, "key": request["key"], "result": {"behavior": "allow"}})
        wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])
        allowed = [f["response"]["response"] for f in fixture.frames("control_response") if f["response"].get("response", {}).get("allowed") is True]
        assert allowed[-1]["updatedInput"]["command"] == "printf synthetic", allowed

        send(page, "question")
        request = wait_snapshot(page, fixture.uid, lambda raw: bool(raw["requests"]))["raw"]["requests"][0]
        assert request["type"] == "question" and request["questions"][0]["multiSelect"] is False
        post(page, "respond", {"uid": fixture.uid, "key": request["key"], "result": {"answers": {"Choose a synthetic answer?": "Beta"}}})
        expect(page.locator(".sdk-live")).to_contain_text("CodeBuddy synthetic final question")
        wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])
        assert any("Beta" in json.dumps(frame) for frame in fixture.frames("control_response"))
        capture(page, "codebuddy-sdk-mobile-dark.png")

        page.locator("#a-view-switch").click()
        menu = page.locator("#session-view-menu")
        capture(page, "codebuddy-subagents-menu-mobile-dark.png")
        menu.get_by_role("menuitem").filter(has_text="Synthetic experiment 1").click()
        expect(page.locator("#msgs").get_by_text("First experiment finished", exact=True)).to_be_visible()
        capture(page, "codebuddy-subagent-mobile-dark.png")
        page.locator("#a-view-switch").click()
        menu.locator('button[data-agent=""]').click()
        expect(page.locator("#sdk-send")).to_be_enabled()

        send(page, "error")
        error = wait_snapshot(page, fixture.uid, lambda raw: bool(raw.get("error")))
        assert "synthetic native execution failure" in error["raw"]["error"] and error["raw"]["error_kind"] == "turn"

        # New sessions get a client-minted UUID and the native project directory naming.
        created = receipt(post(page, "create", {"source": "codebuddy", "request_id": "create-one", "cwd": str(fixture.cwd),
                                                "model": "fake-buddy", "effort": "low"}))
        identity = uuid.UUID(created["session_id"])
        assert str(identity) == created["session_id"] and identity.version == 4 and identity.variant == uuid.RFC_4122, created
        path = fixture.projects / project_key(fixture.cwd) / (created["session_id"] + ".jsonl")
        assert created["uid"] == native_uid(path) and not path.exists(), created
        again = receipt(post(page, "create", {"source": "codebuddy", "request_id": "create-one", "cwd": str(fixture.cwd),
                                              "model": "fake-buddy", "effort": "low"}))
        assert again["uid"] == created["uid"]
        post(page, "open", {"uid": created["uid"]})
        assert not path.exists(), "open/initialize wrote a fake native history"
        spawn = fixture.frames("spawn")[-1]
        assert spawn["args"][spawn["args"].index("--session-id") + 1] == created["session_id"], spawn
        assert "--model" in spawn["args"] and "--effort" in spawn["args"], spawn
        post(page, "turn", {"uid": created["uid"], "request_id": "new-first-turn", "text": "created in SDK"})
        wait_snapshot(page, created["uid"], lambda raw: not raw["running"] and bool(raw["items"]))
        assert path.is_file()
        assert json.loads(path.read_text().splitlines()[0])["sessionId"] == created["session_id"]
        assert not any(frame["args"][frame["args"].index("--resume") + 1:][:1] == [created["session_id"]]
                       for frame in fixture.frames("spawn") if "--resume" in frame["args"])

        # Unsupported controls are refused, never forwarded to the model.
        refused = post(page, "rename", {"uid": fixture.uid, "title": "x", "request_id": "r1"}, ok=False)
        assert "unsupported" in json.dumps(refused), refused
        assert not user_prompts(fixture, "/rename x")

        # An independently running CLI for the same SID is observed and respected.
        independent = fixture.root / "proc/424242"
        independent.mkdir()
        (independent / "cmdline").write_bytes(("node\0/opt/bin/codebuddy\0--resume\0" + created["session_id"] + "\0").encode())
        (independent / "stat").write_text("424242 (node) S 1 " + " ".join(["0"] * 17) + " 100\n")
        conflict = post(page, "turn", {"uid": created["uid"], "request_id": "busy", "text": "must not send"}, ok=False)
        assert "busy" in json.dumps(conflict) or "independent" in json.dumps(conflict), conflict
        assert not user_prompts(fixture, "must not send")
        assert (independent / "stat").is_file(), "independent writer was modified"

        assert not errors, errors
        assert not list((fixture.root / "host").glob("*.session")), "SDK path started a PTY"
    finally:
        context.close()


def restart_check(fixture, binary, browser):
    """A node restart re-attaches the sdkhost child instead of launching again."""
    from playwright.sync_api import expect
    with fixture.server(binary, preserve_sdkhosts=True) as base:
        context = browser.new_context(service_workers="block")
        try:
            page = context.new_page()
            page.goto(base, wait_until="networkidle")
            open_sdk(page, fixture, expect)
            send(page, "hold subagents")
            expect(page.locator(".sdk-live")).to_contain_text("streaming CodeBuddy progress")
        finally:
            context.close()
    with fixture.server(binary) as base:
        context = browser.new_context(service_workers="block")
        try:
            page = context.new_page()
            page.goto(base, wait_until="networkidle")
            open_sdk(page, fixture, expect)
            assert len(fixture.frames("spawn")) == 1, "restart launched a second runtime"
            assert len(user_prompts(fixture, "hold subagents")) == 1
            page.locator("#sdk-stop").click()
            expect(page.locator(".sdk-live")).to_contain_text("CodeBuddy interrupted")
            raw = wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])["raw"]
            assert raw["error"] is None and raw["runtime_error"] is None and not raw["requests"], raw
        finally:
            context.close()


def buffered_recovery_check(fixture, binary, browser):
    from playwright.sync_api import expect

    with fixture.server(binary, preserve_sdkhosts=True) as base:
        context = browser.new_context(service_workers="block")
        try:
            page = context.new_page()
            page.goto(base, wait_until="networkidle")
            open_sdk(page, fixture, expect)
            send(page, "recover offline output")
            expect(page.locator(".sdk-live")).to_contain_text("Ready to write offline output")
        finally:
            context.close()
    (fixture.cwd / "write-offline-output").touch()
    deadline = time.monotonic() + 10
    while not (fixture.cwd / "offline-output-written").exists():
        assert time.monotonic() < deadline, "fake CLI did not write its offline backlog"
        time.sleep(0.02)
    with fixture.server(binary) as base:
        context = browser.new_context(service_workers="block")
        try:
            page = context.new_page()
            page.goto(base, wait_until="networkidle")
            started = time.monotonic()
            page.locator(f'#side .item[data-uid="{fixture.uid}"]').click()
            expect(page.locator(".native-sdk-pane .sdk-status")).to_have_text("就绪", timeout=10000)
            print(f"PASS CodeBuddy offline output recovered to browser ready in {time.monotonic() - started:.2f}s")
            expect(page.locator(".native-sdk-pane")).to_contain_text("CodeBuddy synthetic final recover offline output")
            expect(page.locator("#sdk-send")).to_be_enabled()
            raw = snapshot(page, fixture.uid)["raw"]
            assert raw["last_turn"]["status"] == "completed" and not raw["running"], raw["last_turn"]
            assert len(fixture.frames("spawn")) == 1
            assert len(user_prompts(fixture, "recover offline output")) == 1
        finally:
            context.close()


def startup_recovery_check(fixture, binary, screenshots, browser):
    from playwright.sync_api import expect

    checkpoint = fixture.root / "state/sdk-adapters/codebuddy" / (fixture.uid.encode().hex() + ".json")
    detail = "codebuddy_sdk: native stream session_id differs from selected session"

    def verify_previous_turn(page, filename):
        if screenshots:
            screenshots.mkdir(parents=True, exist_ok=True)
            page.screenshot(path=str(screenshots / filename), full_page=True)
        status = page.locator(".native-sdk-pane .sdk-status")
        expect(status.get_by_role("status")).to_have_text("就绪")
        expect(status).to_have_attribute("data-state", "ready")
        expect(page.locator("#sdk-send")).to_be_enabled()
        status.click()
        details = page.get_by_role("dialog", name="完整状态")
        expect(details).to_be_visible()
        expect(details).to_contain_text("未完成：上一回合未正常结束")
        page.keyboard.press("Escape")
        raw = snapshot(page, fixture.uid)["raw"]
        assert not raw["running"], raw
        assert raw["error"] is None and raw["runtime_error"] is None, raw
        assert raw["last_turn"] == {"status": "incomplete", "error": detail}, raw
        assert len(user_prompts(fixture, "wrong SID at startup")) == 1
        assert len(fixture.frames("spawn")) == 2

    with fixture.server(binary, preserve_sdkhosts=True) as base:
        context = browser.new_context(viewport={"width": 390, "height": 844}, color_scheme="light")
        try:
            page = context.new_page()
            page.goto(base, wait_until="networkidle")
            open_sdk(page, fixture, expect)
            send(page, "wrong SID at startup")
            wait_snapshot(page, fixture.uid, lambda raw: raw["error"] == detail)
            deadline = time.monotonic() + 10
            while json.loads(checkpoint.read_text())["host_key"] is not None:
                assert time.monotonic() < deadline, "rejected native CLI did not exit"
                time.sleep(0.05)
            page.reload(wait_until="networkidle")
            open_sdk(page, fixture, expect)
            verify_previous_turn(page, "codebuddy-reopened-mobile-light.png")
        finally:
            context.close()

    # Older builds persisted the previous error alongside a healthy replacement PID.
    saved = json.loads(checkpoint.read_text())
    assert saved["ready"] and saved["replaying"] and not saved["turns"], saved
    saved.update(error=detail, error_kind="transport", last_turn=None)
    checkpoint.write_text(json.dumps(saved))
    with fixture.server(binary) as base:
        context = browser.new_context(viewport={"width": 1280, "height": 900}, color_scheme="dark")
        try:
            page = context.new_page()
            page.goto(base, wait_until="networkidle")
            open_sdk(page, fixture, expect)
            verify_previous_turn(page, "codebuddy-reattached-wide-dark.png")
            send(page, "continue after restart")
            expect(page.locator(".sdk-live")).to_contain_text("CodeBuddy synthetic final continue after restart")
            raw = wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])["raw"]
            assert raw["last_turn"]["status"] == "completed" and raw["error"] is None, raw
            expect(page.locator(".native-sdk-pane .sdk-status")).to_have_text("就绪")
            assert len(user_prompts(fixture, "continue after restart")) == 1
            assert len(fixture.frames("spawn")) == 2
        finally:
            context.close()


def direct_check(fixture, binary, browser):
    from playwright.sync_api import expect

    with fixture.server(binary, hosted=False) as base:
        context = browser.new_context()
        try:
            page = context.new_page()
            page.goto(base, wait_until="networkidle")
            open_sdk(page, fixture, expect)
            for prompt in ("direct first turn", "direct second turn"):
                send(page, prompt)
                expect(page.locator(".sdk-live")).to_contain_text("CodeBuddy synthetic final " + prompt)
                wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])
                assert len(user_prompts(fixture, prompt)) == 1
            assert len(fixture.frames("spawn")) == 1, "direct writer did not survive the first result"
            assert not (fixture.root / "state/sdkhost").exists(), "test unexpectedly used persistent sdkhost"
            send(page, "hold")
            wait_snapshot(page, fixture.uid, lambda raw: raw["running"])
            page.locator("#sdk-stop").click()
            wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])
            assert any(f["request"].get("subtype") == "interrupt" for f in fixture.frames("control_request"))
        finally:
            context.close()


def main():
    from playwright.sync_api import sync_playwright
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(headless=True, args=["--no-sandbox"])
        try:
            with tempfile.TemporaryDirectory(prefix="sessiondock-codebuddy-sdk-") as temporary:
                fixture = CodebuddyFixture(Path(temporary))
                with fixture.server(args.binary) as base:
                    browser_check(fixture, base, args.screenshots, browser)
            with tempfile.TemporaryDirectory(prefix="sessiondock-codebuddy-sdk-restart-") as temporary:
                restart_check(CodebuddyFixture(Path(temporary)), args.binary, browser)
            with tempfile.TemporaryDirectory(prefix="sessiondock-codebuddy-sdk-backlog-") as temporary:
                buffered_recovery_check(CodebuddyFixture(Path(temporary)), args.binary, browser)
            with tempfile.TemporaryDirectory(prefix="sessiondock-codebuddy-sdk-startup-") as temporary:
                startup_recovery_check(CodebuddyFixture(Path(temporary)), args.binary, args.screenshots, browser)
            with tempfile.TemporaryDirectory(prefix="sessiondock-codebuddy-sdk-direct-") as temporary:
                direct_check(CodebuddyFixture(Path(temporary)), args.binary, browser)
        finally:
            browser.close()
    print("PASS CodeBuddy native SDK: read-model listing, replay suppression, settings, send/dedupe/stop, subagent navigation/live history/stream isolation, approval/question answers, create naming, unsupported controls, writer conflict, startup error recovery, restart re-attach")


if __name__ == "__main__":
    main()
