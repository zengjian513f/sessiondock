#!/usr/bin/env python3
"""Kiro SDK/CLI capability gating and interaction through real isolated nodes and Hub."""
from __future__ import annotations
import argparse
from contextlib import ExitStack
import json
import sqlite3
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace

from kiro_sdk_fixtures import FakeKiroAcp, KiroFixture


class HubKiroPeer(FakeKiroAcp):
    def config_options(self):
        options = super().config_options()
        models = next(opt for opt in options if opt["id"] == "model")["options"]
        models.extend([
            {"value": "limited-effort", "name": "Limited effort",
             "_meta": {"kiro": {"hasEffort": True, "effortLevels": ["low"]}}},
            {"value": "no-effort", "name": "No effort", "_meta": {"kiro": {"hasEffort": False}}},
        ])
        if self.model == "startup-limited":
            models.append({"value": self.model, "name": self.model,
                           "_meta": {"kiro": {"effortLevels": ["low"]}}})
        return options

    def run_prompt(self, message):
        text = " ".join(block.get("text", "") for block in message["params"].get("prompt", []))
        if self.hide_startup_effort:
            # The first prompt populates the model catalog. Its menu reports
            # the model default while session/list retains the selected effort.
            self.hide_startup_effort = False
            menu = self.config_options()
            for opt in menu:
                if opt["id"] == "model":
                    choice = next(item for item in opt["options"] if item["value"] == self.model)
                    choice["_meta"] = {"kiro": {"defaultEffortLevel": "medium"}}
                elif opt["id"] == "effortLevel":
                    opt["currentValue"] = "medium"
            self.update("config_option_update", configOptions=menu)
        self.append_v3_message("user", text)
        answer = "合成回复：这条消息已经通过 Hub 到达 Kiro 会话。"
        self.append_v3_message("assistant", answer)
        self.update("agent_message_chunk", content={"type": "text", "text": answer})
        self.reply(message, {"stopReason": "end_turn"})


def fake_main():
    if "acp" in sys.argv:
        peer = HubKiroPeer()
        for line in sys.stdin:
            if line.strip():
                peer.handle(json.loads(line))
    else:
        from kiro_sdk_fixtures import main
        sys.argv.remove("--fake-hub-kiro")
        main()


def exercise_cli_effort(browser, base, fixture, binary, node_service, restart):
    from playwright.sync_api import expect
    from session_cli_browser import cli

    nid = (fixture.root / "ids/node-id").read_text().strip()
    parent = f"kiro:{nid}~{fixture.sid}"

    def cmd(*args):
        return cli(binary.resolve(), base, fixture.home, node_service, *args, legacy=False)

    hidden = fixture.sessions / "hide-startup-effort"
    hidden.touch()
    try:
        receipt = cmd("create", "sdk", "--node", nid, "--source", "kiro", "--cwd", fixture.work,
                      "--model", "claude-haiku-5.5", "--effort", "high", "--parent", parent,
                      "--request-id", "late-effort-catalog", "-p", "Verify the delayed effort menu.")
    finally:
        hidden.unlink()
    sid = receipt["sid"]
    native_sid = sid.split("~")[-1]
    native_file = fixture.sessions / "bucket_v3" / native_sid / "session.json"
    assert json.loads(native_file.read_text())["effortLevel"] == "high"
    new = fixture.received("session/new")[-1]["params"]["_meta"]["kiro"]
    assert (new["modelId"], new["effortLevel"]) == ("claude-haiku-5.5", "high")

    def watch(expected):
        raw = cmd("watch", sid, "--once", "--timeout", "10")["raw"]
        menu = next(o for o in raw["configOptions"] if o["id"] == "effortLevel")
        values = (raw["effort"], raw["settings"]["effort"], menu["currentValue"])
        assert values == (expected,) * 3, values

    def open_session(page):
        page.goto(f"{base}/?sid=kiro:{native_sid}&node={nid}", wait_until="domcontentloaded")
        page.locator("#a-sdk").click()
        expect(page.locator(".sdk-live")).to_contain_text("合成回复")

    page = browser.new_page()
    open_session(page)
    watch("high")
    expect(page.locator("#sdk-effort")).to_have_value("high")
    page.goto("about:blank")

    def simulate_old_checkpoint():
        # Reproduce what an older reducer persisted after consuming the menu.
        for db_path in (fixture.root / "state/sdk-adapters/kiro").glob("*.sqlite"):
            with sqlite3.connect(db_path) as db:
                state = json.loads(db.execute("SELECT state FROM checkpoint WHERE id=1").fetchone()[0])
                if state["session_id"] != native_sid:
                    continue
                state.pop("effort_evidence", None)
                state["catalog_effort"] = None
                state["effort"] = "medium"
                next(o for o in state["config_options"] if o["id"] == "effortLevel")["currentValue"] = "medium"
                db.execute("UPDATE checkpoint SET state=? WHERE id=1", (json.dumps(state),))
                return
        raise AssertionError("missing Kiro checkpoint")

    counts = [len(fixture.received(method)) for method in ("session/new", "session/load", "session/prompt")]
    restart(simulate_old_checkpoint)
    open_session(page)
    watch("high")
    expect(page.locator("#sdk-effort")).to_have_value("high")
    assert counts == [len(fixture.received(method)) for method in ("session/new", "session/load", "session/prompt")]
    page.locator("#sdk-effort").select_option("medium")
    expect(page.locator("#sdk-effort")).to_be_enabled()
    page.wait_for_function("SdkView.raw.effort === 'medium'")
    watch("medium")
    assert json.loads(native_file.read_text())["effortLevel"] == "medium"
    # A native peer that echoes arbitrary values is insufficient evidence of support.
    prompt_count = len(fixture.received("session/prompt"))
    for model, effort, expected, deferred in (
        ("limited-effort", "high", "不支持", False),
        ("no-effort", "low", "不支持", False),
        ("startup-limited", "high", "不支持", True),
        ("unlisted-efforts", "high", "未确认", True),
    ):
        before_new = len(fixture.received("session/new"))
        hidden.touch()
        try:
            failure = cli(binary.resolve(), base, fixture.home, node_service, "create", "sdk",
                          "--node", nid, "--source", "kiro", "--cwd", fixture.work, "--model", model,
                          "--effort", effort, "-p", "Must not reach the model.", succeeds=False, legacy=False)
        finally:
            hidden.unlink()
        assert model in failure and expected in failure, failure
        creates = fixture.received("session/new")
        assert len(creates) == before_new + int(deferred)
        if deferred:
            assert "effortLevel" not in creates[-1]["params"]["_meta"]["kiro"]
    assert len(fixture.received("session/prompt")) == prompt_count
    page.close()
    print("Kiro CLI Hub create, watch, legacy reattach and explicit effort change: PASS", flush=True)


def exercise(browser, base, fixture, disabled_fixture, width, theme, screenshots, missing=False):
    from playwright.sync_api import expect
    from sdk_ui_fixtures import start_sdk
    context = browser.new_context(viewport={"width": width, "height": 900}, color_scheme=theme,
                                  service_workers="block")
    context.route("**/*", lambda route: route.continue_() if route.request.url.startswith(base + "/") else route.abort())
    page = context.new_page()
    page.set_default_timeout(20000)
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.goto(base, wait_until="domcontentloaded")
    page.wait_for_function("T.listLoaded && Object.values(Nodes.capabilities).some(cap => cap.native_sdks?.kiro === true)")
    page.wait_for_function("async sid => { await loadSessions(true); return S.sessions.some(row => row.sid === sid); }", arg=fixture.sid, polling=300)
    uid = page.evaluate("sid => S.sessions.find(row => row.sid === sid && Nodes.capabilities[nodeOf(row.uid)]?.native_sdks?.kiro === true)?.uid", fixture.sid)
    assert uid and "~" in uid, uid
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    expect(page.locator("#a-chat")).to_be_visible()
    expect(page.locator("#a-term")).to_be_visible()
    if missing:
        expect(page.locator("#a-sdk")).to_be_hidden()
        print("REPRODUCED: real Hub meta omits Kiro while node advertises it", page.evaluate("({hub:SessionDockCapabilities.config.native_sdks,node:Nodes.capabilities[nodeOf(S.sel)].native_sdks})"), flush=True)
        if screenshots:
            page.screenshot(path=str(screenshots / "kiro-hub-before.png"), full_page=True)
        context.close()
        return

    def header_pair():
        expect(page.locator("#a-sdk")).to_be_visible()
        expect(page.locator("#a-term")).to_be_visible()
        expect(page.locator("#a-chat")).to_be_visible()
        # Header metadata updates replace these buttons. Read both rectangles
        # in the same browser turn so a replacement cannot split the assertion.
        page.wait_for_function("""() => {
          const sdk = document.querySelector('#a-sdk')?.getBoundingClientRect();
          const cli = document.querySelector('#a-term')?.getBoundingClientRect();
          return sdk?.width > 0 && cli?.width > 0 && Math.abs(sdk.y-cli.y) < 3 && sdk.x < cli.x;
        }""")

    def shot(state):
        header_pair()
        if screenshots:
            page.screenshot(path=str(screenshots / f"kiro-hub-{width}-{theme}-{state}.png"), full_page=True)

    def check_history_refresh(expected):
        # A later task can correct the buttons before Playwright polls them.
        # Sample each replacement header as soon as the browser attaches it.
        states = page.evaluate("""async () => {
          const {data, bytes} = await fetchMessages(S.sel, {windowed: true});
          if (!data.reset) throw new Error('Expected a full history snapshot');
          const detail = document.querySelector('#detail'), states = [];
          const sample = () => states.push(
            [...detail.querySelectorAll('.session-views button.on, .session-views [aria-pressed="true"]')]
              .map(b => [b.id, b.classList.contains('on'), b.ariaPressed]));
          const observer = new MutationObserver(sample);
          observer.observe(detail, {childList: true});
          try {
            await applyDiff(S.sel, data, bytes, S.agent);
            sample();
          } finally { observer.disconnect(); }
          return states;
        }""")
        assert all(state == [[f"a-{expected}", True, "true"]] for state in states), (expected, states)

    def stop():
        button = page.locator('#a-session-toggle[aria-label="停止会话"]')
        if not button.is_visible():
            page.locator("#a-more").click()
        with page.expect_response(lambda response: response.url.endswith(("/api/session/stop", "/api/native-sdk/stop")) and response.request.method == "POST") as result:
            button.click()
            popup = page.locator("dialog.app-popup")
            if popup.is_visible():
                popup.get_by_role("button", name="确定", exact=True).click()
        assert result.value.ok, result.value.text()

    header_pair()
    page.locator("#a-sdk").click()
    # Viewing history and focusing the composer do not start an idle SDK.
    start_sdk(page)
    page.wait_for_function("SdkView.connected && !SdkView.readOnly")
    page.locator("#sdk-input").fill("请确认这条消息能正常到达当前会话。")
    page.locator("#sdk-send").click()
    expect(page.locator(".sdk-live")).to_contain_text("合成回复：这条消息已经通过 Hub 到达 Kiro 会话。")
    page.wait_for_function("!SdkView.running && SdkView.raw.last_turn?.status === 'completed'")
    check_history_refresh("sdk")
    shot("sdk")
    for kind in ("chat", "info", "resources"):
        page.locator(f"#a-{kind}").click()
        check_history_refresh(kind)
        shot(kind)
    page.locator("#a-sdk").click()
    page.reload(wait_until="domcontentloaded")
    expect(page.locator("#sdk-input")).to_be_visible()
    page.wait_for_function("SdkView.connected && !SdkView.readOnly")
    assert page.evaluate("S.sel") == uid
    shot("refreshed-sdk")
    stop()
    expect(page.locator("#a-term")).to_be_enabled()
    with page.expect_response(lambda response: response.url.endswith("/api/term/takeover")) as takeover:
        page.locator("#a-term").click()
    assert takeover.value.ok and takeover.value.json().get("ok") and not takeover.value.json().get("needs_confirm"), takeover.value.text()
    assert takeover.value.json().get("state") != "failed", takeover.value.text()
    # The UI waits for the newly launched terminal to enter the node's live
    # inventory before attaching; the Hub's routed inventory adds a round trip.
    expect(page.locator("#termpane")).to_be_visible(timeout=20000)
    try:
        page.wait_for_function("T.ws?.readyState === WebSocket.OPEN")
    except Exception:
        print("CLI diagnostics", json.dumps({"receipt": takeover.value.json(), "frames": fixture.received(),
              "browser": page.evaluate("""async () => ({selected:S.sel, uid:T.uid, name:T.name,
                list:T.list, ws:T.ws?.readyState, text:document.querySelector('#termpane')?.innerText,
                live:await (await fetch('/api/live?force=1')).json(),
                terminals:await (await fetch('/api/term/list')).json()})""")}, ensure_ascii=False), flush=True)
        raise
    page.wait_for_function("Array.from({length:T.term.buffer.active.length},(_,i)=>T.term.buffer.active.getLine(i)?.translateToString()||'').join('\\n').includes('Kiro CLI v3 Interactive Terminal')")
    check_history_refresh("term")
    shot("cli")
    page.reload(wait_until="domcontentloaded")
    expect(page.locator("#termpane")).to_be_visible(timeout=20000)
    shot("refreshed-cli")
    stop()

    # SDK creation must use the native SDK model endpoint through the Hub,
    # rather than silently falling back to the CLI model catalog.
    if page.locator("#detail .mobile-back").is_visible():
        page.locator("#detail .mobile-back").click()
    from new_session_model_browser import open_dialog
    model_responses = []
    def record_models(response):
        if response.url.endswith("/api/native-sdk/models") and response.request.post_data_json.get("source") == "kiro":
            model_responses.append(response)
    page.on("response", record_models)
    open_dialog(page)
    page.locator("#new-node").select_option(page.evaluate("uid => nodeOf(uid)", uid))
    page.locator('label:has(input[name="new-source"][value="kiro"])').click()
    expect(page.locator("#new-model")).to_be_enabled()
    page.locator("#new-model").click()
    page.locator('#new-model-options [title="claude-haiku-5.5"]').click()
    page.remove_listener("response", record_models)
    assert model_responses and all(response.ok for response in model_responses), [response.status for response in model_responses]
    assert any(response.request.post_data_json.get("_node") == page.evaluate("uid => nodeOf(uid)", uid) for response in model_responses)
    page.locator("#new-cwd").fill(str(fixture.work))
    with page.expect_response(lambda response: response.url.endswith("/api/native-sdk/create")) as created:
        page.locator("#new-session-go").click()
    assert created.value.ok, created.value.text()
    assert "~" in created.value.json()["uid"]
    expect(page.locator("#sdk-input")).to_be_visible()
    page.locator("#sdk-input").fill("请确认新建会话也能收到这条消息。")
    page.locator("#sdk-send").click()
    expect(page.locator(".sdk-live")).to_contain_text("合成回复：这条消息已经通过 Hub 到达 Kiro 会话。")
    page.wait_for_function("!SdkView.running && SdkView.raw.last_turn?.status === 'completed'")
    shot("created-sdk")
    stop()

    # A second real node has the provider explicitly disabled. Hub support
    # must not bypass that node's capability or expose its SDK controls.
    if page.locator("#detail .mobile-back").is_visible():
        page.locator("#detail .mobile-back").click()
    page.wait_for_function("async sid => { await loadSessions(true); return S.sessions.some(row => row.sid === sid && Nodes.capabilities[nodeOf(row.uid)]?.native_sdks?.kiro !== true); }", arg=disabled_fixture.sid, polling=300)
    disabled_uid = page.evaluate("sid => S.sessions.find(row => row.sid === sid && Nodes.capabilities[nodeOf(row.uid)]?.native_sdks?.kiro !== true).uid", disabled_fixture.sid)
    page.locator(f'#side .item[data-uid="{disabled_uid}"]').click()
    expect(page.locator("#a-sdk")).to_be_hidden()
    expect(page.locator("#a-chat")).to_be_visible()
    expect(page.locator("#a-term")).to_be_visible()
    if screenshots:
        page.screenshot(path=str(screenshots / f"kiro-hub-{width}-{theme}-disabled.png"), full_page=True)
    assert not disabled_fixture.received("session/load"), "Disabled node unexpectedly started Kiro SDK"
    assert not errors, errors
    context.close()


def main():
    if "--fake-hub-kiro" in sys.argv:
        return fake_main()
    from playwright.sync_api import sync_playwright
    from codex_sdk_browser import server
    from history_fixtures import BINARY
    from hub_fixtures import Hub, free_port
    from node_auth_fixtures import TOKEN, node_env
    from private_hosts import private_hosts
    from sdkhost_fixtures import stop_private_sdkhosts
    from send_browser import initialize
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--hub-binary", type=Path)
    parser.add_argument("--screenshots", type=Path)
    parser.add_argument("--effort-only", action="store_true")
    parser.add_argument("--expect-missing-sdk", action="store_true", help="Reproduce the pre-fix missing Hub capability")
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    # Keep the generated PTY Unix socket below Linux's 108-byte sun_path,
    # including node subdirectories and the host's native session name.
    with tempfile.TemporaryDirectory(prefix="sd-khub-") as temporary:
        root = Path(temporary)
        fixtures = []
        try:
            with ExitStack() as stack:
                nodes = []
                for name, enabled in (("KiroEnabled", True), ("KiroDisabled", False)):
                    node_root = root / name
                    node_root.mkdir()
                    for directory in ("claude", "codex", "grok", "state"):
                        (node_root / directory).mkdir()
                    fixture = KiroFixture(node_root, args.binary.resolve().with_name("ptyhost"))
                    fixtures.append(fixture)
                    config = json.loads(fixture.launcher.read_text())
                    config["profiles"][0]["args"] = [str(Path(__file__).resolve()), "--fake-hub-kiro"]
                    fixture.launcher.write_text(json.dumps(config))
                    initialize("--initialize-lifecycle", node_root / "ledger", args.binary.resolve())
                    port = free_port()
                    env = {**fixture.env, **node_env(node_root, port, "127.0.0.0/8"),
                           "SESSIONDOCK_NATIVE_SDKS": "auto" if enabled else "off",
                           "SESSIONDOCK_LIFECYCLE_DIR": str(node_root / "ledger"),
                           "SESSIONDOCK_STATE_DIR": str(node_root / "state"),
                           "SESSIONDOCK_PTYHOST_DIR": str(fixture.host_dir)}
                    stack.enter_context(private_hosts(fixture.host_dir))
                    service = stack.enter_context(ExitStack())
                    def start_service(service=service, node_root=node_root, env=env):
                        return service.enter_context(server(SimpleNamespace(root=node_root), args.binary, "off", env))
                    local = start_service()
                    if enabled:
                        enabled_local = local
                        def restart(edit, service=service, start=start_service):
                            service.close()
                            edit()
                            start()
                    nodes.append(SimpleNamespace(name=name, token=TOKEN, port=port))
                hub_root = root / "hub"
                hub_root.mkdir()
                hub = Hub((args.hub_binary or args.binary.with_name("sessiondock-hub")).resolve(), hub_root, nodes)
                hub.start()
                stack.callback(hub.stop)
                with sync_playwright() as playwright:
                    browser = playwright.chromium.launch(headless=True)
                    try:
                        if not args.expect_missing_sdk:
                            exercise_cli_effort(browser, f"http://127.0.0.1:{hub.port}", fixtures[0],
                                                args.binary, enabled_local, restart)
                        if args.effort_only:
                            return
                        combinations = [(1280, "light")] if args.expect_missing_sdk else [(1280, "light"), (390, "dark"), (1280, "dark"), (390, "light")]
                        for width, theme in combinations:
                            print(f"Kiro Hub browser: {width} {theme}", flush=True)
                            exercise(browser, f"http://127.0.0.1:{hub.port}", fixtures[0], fixtures[1], width, theme, args.screenshots, args.expect_missing_sdk)
                    finally:
                        browser.close()
        finally:
            for fixture in fixtures:
                stop_private_sdkhosts(fixture.root)
    print("Kiro Hub missing SDK reproduced" if args.expect_missing_sdk else "Kiro Hub SDK/CLI browser: PASS")


if __name__ == "__main__":
    main()
