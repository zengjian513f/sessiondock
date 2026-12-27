#!/usr/bin/env python3
"""Machine settings: the AI client matrix — versions, newest versions and a manual update.

A real Rust node with synthetic CLI profiles only: a fake Codex whose `update`
prints coloured, carriage-return progress, waits, then raises its version; a
fake Claude whose `update` fails with an error on stderr; and a Grok profile
whose command is missing (status 127), which gets no column. A fake `curl`
first on the profiles' PATH answers Codex's newest-version lookup and fails
Claude's, so no network is used: Claude's cell stays shown with a faded arrow
("unknown") and says the lookup failed. Newest versions arrive in the
background and the page polls until they do.
Installed-version probes are counted: concurrent reads, polling and reopening
settings reuse the cache, including the missing CLI; updates refresh it at once.
A successful installer that leaves the configured executable on an older
release must report the version still visible to SessionDock.
The matrix is exercised twice through the real UI: on the node's own page, and
on a real `sessiondock-hub` page whose requests reach the node through the
explicit `/api/nodes/<id>/api/…` proxy, next to a fake node that has Codex only
(its Claude cell reads 无, and its Codex, with no newest version of its own,
stays unknown). Mocked replies on that Hub exercise different Grok release
channels and distinguish rejected submissions from interrupted polling.
Restarting the private node checks saved results and interrupted updates.
The update receives the profile's fixed arguments
and a closed stdin; a second request while one is running is refused, and an
unknown profile ID is 404. No real CLI, native CLI home or production directory
is touched.
"""
from __future__ import annotations


import argparse
import json
import os
import re
from pathlib import Path
import shlex
import subprocess
import tempfile
from types import SimpleNamespace

from playwright.sync_api import TimeoutError as PlaywrightTimeout, expect, sync_playwright

from history_fixtures import REPO, BINARY, Corpus, isolated_server
from hub_fixtures import FakeNode, Hub, free_port
from private_hosts import private_hosts

HUB_BINARY = BINARY.parent / ("sessiondock-hub.exe" if os.name == "nt" else "sessiondock-hub")
CODEX_ARGS = ["--enable", "default_mode_request_user_input", "-c", "suppress_unstable_features_warning=true"]
OLD, NEW = "0.159.0", "0.200.0"

FAKE_CODEX = """#!/bin/sh
state="$SESSIONDOCK_TEST_CLI_STATE"
eval "last=\\${$#}"
case "$last" in
  --version)
    echo probe >> "$state/codex.probes"
    sleep 0.3
    printf 'codex-cli %s\\n' "$(cat "$state/codex.version")" ;;
  update)
    printf '%s\\n' "$@" > "$state/codex.argv"
    if IFS= read -r line; then echo stdin-open > "$state/codex.stdin"; else echo stdin-closed > "$state/codex.stdin"; fi
    printf '\\033[32m==>\\033[0m Updating Codex CLI\\n10%%\\r50%%\\r100%%\\n'
    while [ -e "$state/codex.pause-update" ]; do sleep 0.1; done
    sleep 1.5
    if [ ! -e "$state/codex.keep-version" ]; then
      printf '%s' "$SESSIONDOCK_TEST_NEW" > "$state/codex.version"
    fi
    printf 'Codex CLI %s installed successfully.\\n' "$SESSIONDOCK_TEST_NEW"
    ;;
  *) exit 2 ;;
esac
"""
FAKE_CLAUDE = """#!/bin/sh
eval "last=\\${$#}"
case "$last" in
  --version)
    echo probe >> "$SESSIONDOCK_TEST_CLI_STATE/claude.probes"
    sleep 0.3
    printf '2.1.1 (Claude Code)\\n' ;;
  update) printf 'Checking for updates\\nAuthorization: Bearer fake-secret-value\\n'
          printf 'Error: network unreachable\\n' >&2; exit 3 ;;
  *) exit 2 ;;
esac
"""
MISSING = "#!/bin/sh\necho probe >> \"$SESSIONDOCK_TEST_CLI_STATE/grok.probes\"\nexit 127\n"
FAKE_CURL = """#!/bin/sh
eval "url=\\${$#}"
case "$url" in
  */@openai/codex/latest) sleep 2.5; printf '{"name":"@openai/codex","version":"%s"}\\n' "$SESSIONDOCK_TEST_NEW" ;;
  *) exit 22 ;;
esac
"""


def open_machines(page):
    # A narrow header folds Settings into the More menu once the machine list has loaded,
    # so a visibility check can go stale before the click: decide again on each attempt.
    for attempt in range(5):
        try:
            if not page.locator("#settings").is_visible():
                page.locator("#header-more-btn").click(timeout=3000)
            page.locator("#settings").click(timeout=3000)
            break
        except PlaywrightTimeout:
            if attempt == 4:
                raise
            page.keyboard.press("Escape")
    page.click(".settings-tab[data-tab='machines']")
    page.wait_for_selector("#settings-machines:not([hidden])")


def matrix_row(page, machine):
    return page.locator("#client-matrix tbody tr").filter(has=page.locator("th", has_text=machine))


def probe_counts(state):
    return {source: len((state / f"{source}.probes").read_text().splitlines())
            for source in ("codex", "claude", "grok")}


def concurrent_reads(page, base):
    answers = page.evaluate("""base => Promise.all(Array.from({length: 8}, () =>
      fetch(base + '/api/clients').then(r => r.json())))""", base)
    assert all(len(answer["clients"]) == 3 for answer in answers), answers


def check_unchanged_update(page, state, machine, screenshot=None):
    codex = matrix_row(page, machine).locator('td[data-client-source="codex"]')
    unchanged = state / "codex.keep-version"
    unchanged.touch()
    try:
        codex.locator(".client-update").click()
        expect(codex.locator(".client-update")).to_be_disabled()
        note = f"{machine}：Codex 更新命令已完成，当前仍为 {OLD}。"
        expect(page.locator("#machine-note")).to_have_text(note, timeout=12000)
        expect(codex.locator(".client-version")).to_have_text(OLD)
        expect(codex).to_have_attribute("data-state", "outdated")
        expect(codex).to_have_attribute("title", re.compile(re.escape(note)))
        expect(codex.locator(".client-update")).to_be_enabled()
        if screenshot:
            page.screenshot(path=screenshot)
    finally:
        unchanged.unlink()


def click_update_during_refresh(page, base, machine, screenshot=None):
    """A pre-update read redraws the matrix while the update response is in flight."""
    row = matrix_row(page, machine)
    node = row.get_attribute("data-machine")
    clients_url = base + (f"/api/nodes/{node}" if node else "") + "/api/clients"
    update_url = clients_url + "/update"
    old = page.request.get(clients_url)
    assert old.ok, old.text()
    reads, writes = [], []
    page.route(clients_url, lambda route: reads.append(route))
    page.route(update_url, lambda route: writes.append((route, route.fetch())))
    try:
        with page.expect_request(clients_url):
            page.locator("#settings-tab-machines").click()
        cell = row.locator('td[data-client-source="codex"]')
        button = cell.locator(".client-update")
        with page.expect_request(update_url):
            button.click()
        expect(button).to_have_text("…")
        previous = button.element_handle()
        reads[0].fulfill(response=old)
        page.wait_for_function("(button) => !button.isConnected", arg=previous)
        expect(button).to_have_text("…", timeout=2000)
        expect(button).to_be_disabled()
        expect(cell).to_have_attribute("data-state", "running")
        if screenshot:
            page.screenshot(path=screenshot)
        route, ack = writes[0]
        assert ack.ok and ack.json()["started"], ack.text()
        with page.expect_response(lambda r: r.url == update_url and r.status == 200):
            route.fulfill(response=ack)
        expect(button).to_be_disabled()
    finally:
        page.unroute(clients_url)
        page.unroute(update_url)


def check_machine(page, base, state, machine, initial=OLD, screenshots=None):
    page.goto(base + "/")
    if machine == "本机":
        concurrent_reads(page, base)
        # One startup availability check and one settings probe per profile.
        assert probe_counts(state) == {"codex": 2, "claude": 2, "grok": 2}, probe_counts(state)
    before = probe_counts(state)
    open_machines(page)
    matrix = page.locator("#client-matrix table")
    # Columns are the clients installed on some machine: Grok is missing, OpenCode unconfigured.
    expect(matrix.locator("thead th")).to_have_text(["机器", "Codex", "Claude"])
    row = matrix_row(page, machine)
    codex = row.locator('td[data-client-source="codex"]')
    claude = row.locator('td[data-client-source="claude"]')
    expect(codex.locator(".client-version")).to_have_text(initial)
    expect(codex).to_have_attribute("data-state", "outdated" if initial == OLD else "current")
    expect(codex).to_have_text(f"{initial}↑")                      # just the version and the arrow
    assert NEW in codex.get_attribute("title")
    expect(claude.locator(".client-version")).to_have_text("2.1.1")
    expect(claude).to_have_attribute("data-state", "unknown", timeout=10000)   # its lookup failed
    expect(claude).to_have_text("2.1.1↑")
    expect(claude).to_have_attribute("title", re.compile("最新版本查询失败"))
    assert probe_counts(state) == before, probe_counts(state)

    if initial == OLD:
        # The updater can install elsewhere while this profile still reads its old binary.
        check_unchanged_update(page, state, machine, screenshots / "node-desktop-dark.png" if screenshots else None)
        before = {**before, "codex": before["codex"] + 2}
        assert probe_counts(state) == before, probe_counts(state)

    # A successful update: the button waits while the CLI runs, then the cell is current.
    shot = screenshots / "node-desktop-pending.png" if screenshots and machine == "本机" else None
    click_update_during_refresh(page, base, machine, shot)
    expect(codex.locator(".client-update")).to_have_text("…")
    expect(codex.locator(".client-update")).to_be_disabled()
    expect(codex.locator(".client-version")).to_have_text(NEW, timeout=20000)
    note = (f"{machine}：Codex 已更新 {initial} → {NEW}。" if initial != NEW else
            f"{machine}：Codex 已是最新版本 {NEW}。")
    expect(page.locator("#machine-note")).to_have_text(note)
    expect(codex).to_have_attribute("data-state", "current")
    expect(codex.locator(".client-update")).to_have_text("↑")
    expect(codex.locator(".client-update")).to_be_enabled()
    title = codex.get_attribute("title")
    assert f"Codex CLI {NEW} installed successfully." in title and "\x1b" not in title, title
    assert f"已是最新（{NEW}）" in title and "10%" not in title and "100%" in title, title
    argv = (state / "codex.argv").read_text().splitlines()
    assert argv == CODEX_ARGS + ["update"], argv
    assert (state / "codex.stdin").read_text().strip() == "stdin-closed"

    # A failing update reports the exit status and the CLI's last line of output.
    claude.locator(".client-update").click()
    expect(page.locator("#machine-note")).to_have_text(
        f"{machine}：Claude 更新失败（退出码 3）：Error: network unreachable", timeout=20000)
    expect(page.locator("#machine-note")).to_have_attribute("data-state", "error")
    expect(claude.locator(".client-version")).to_have_text("2.1.1")
    expect(claude.locator(".client-update")).to_be_enabled()
    results = page.locator("#client-results")
    expect(results).to_contain_text(note)
    expect(results).to_contain_text("Error: network unreachable")
    expect(results).not_to_contain_text("fake-secret-value")
    after = {**before, "codex": before["codex"] + 2, "claude": before["claude"] + 2}
    assert probe_counts(state) == after, probe_counts(state)
    # Reopening and reloading the actual settings page must keep those answers.
    page.locator("#settings-dialog .modal-actions button").click()
    open_machines(page)
    expect(codex.locator(".client-version")).to_have_text(NEW)
    page.reload()
    open_machines(page)
    expect(codex.locator(".client-version")).to_have_text(NEW)
    assert probe_counts(state) == after, probe_counts(state)


def api_contract(page, base, state):
    """Unknown profile → 404; a second update while one runs → 409."""
    url = base + "/api/clients/update"
    for profile_id in ("no-such-profile", "shell"):
        rejected = page.request.post(url, data={"id": profile_id})
        assert rejected.status == 404 and rejected.json()["code"] == "unknown_client", rejected.text()

    button = matrix_row(page, "本机").get_by_role("button", name="更新 本机 上的 Codex")
    note = page.locator("#machine-note")
    pause = state / "codex.pause-update"
    pause.touch()
    try:
        # The node accepted an update from another caller since the page's last read.
        started = page.request.post(url, data={"id": "codex-cli-v1"})
        assert started.ok and started.json()["started"], started.text()
        with page.expect_response(url) as duplicate:
            button.click()
        assert duplicate.value.status == 409 and duplicate.value.json()["code"] == "client_update_running"
        expect(note).to_have_text("本机：正在更新 Codex…")
        expect(button).to_have_text("…")
        expect(button).to_be_disabled()
    finally:
        pause.unlink()
    expect(note).to_have_text(f"本机：Codex 已是最新版本 {NEW}。", timeout=20000)
    expect(button).to_be_enabled()


def check_grok_channels(page, base, screenshots):
    """A Windows stable release can be current next to a higher Linux unified number."""
    linux, windows = (matrix_row(page, name) for name in ("NodeA", "NodeB"))
    linux_url, windows_url = (f"{base}/api/nodes/{row.get_attribute('data-machine')}/api/clients"
                              for row in (linux, windows))
    stable = {"id": "grok-cli-v1", "source": "grok", "installed": True,
              "version": "1.0.116", "latest": "1.0.116", "detail": "grok 1.0.116 [stable]"}
    unified = {**stable, "version": "2.0.25", "latest": "2.0.25",
               "detail": "grok 2.0.25 (synthetic, public 1.0.116) [unified]"}
    stale = {"id": "codex-cli-v1", "source": "codex", "installed": True, "version": OLD,
             "detail": f"codex-cli {OLD}", "latest": NEW, "latest_state": "failed"}
    attempts = []
    phase = "idle"

    def submit(route):
        attempts.append(route.request.post_data_json)
        if phase == "offline":
            return route.fulfill(status=503, json={"node_offline": True, "error": "节点连接超时"})
        route.fulfill(json={"started": True})

    def poll(route):
        if phase == "disconnected":
            return route.fulfill(status=503, json={"node_offline": True, "error": "节点连接超时"})
        client = stable.copy()
        if phase == "recovered":
            client["update"] = {"running": False, "ok": True, "code": 0, "started_at": 101,
                                "finished_at": 102, "before": "1.0.116", "after": "1.0.116",
                                "output": "Already up to date (1.0.116)."}
        route.fulfill(json={"clients": [client, stale]})

    page.route(linux_url, lambda route: route.fulfill(json={"clients": [unified]}))
    page.route(windows_url, poll)
    page.route(windows_url + "/update", submit)
    try:
        page.locator("#settings-tab-machines").click()
        cell = windows.locator('td[data-client-source="grok"]')
        button = cell.locator(".client-update")
        note = page.locator("#machine-note")
        expect(linux.locator('td[data-client-source="grok"] .client-version')).to_have_text("2.0.25")
        expect(cell.locator(".client-version")).to_have_text("1.0.116")
        expect(cell).to_have_attribute("data-state", "current")
        expect(cell).not_to_have_attribute("title", re.compile("可更新到"))
        cached = windows.locator('td[data-client-source="codex"]')
        expect(cached).to_have_attribute("data-state", "unknown")
        expect(cached).not_to_have_attribute("title", re.compile("可更新到"))

        phase = "offline"
        button.click()
        expect(note).to_contain_text("未提交")
        expect(button).to_be_enabled()

        phase = "disconnected"
        button.click()
        expect(note).to_contain_text("暂时无法读取更新结果", timeout=12000)
        expect(note).to_contain_text("已受理")
        expect(cell).to_have_attribute("data-state", "unknown")
        expect(button).to_have_text("?")
        expect(button).to_be_disabled()
        if screenshots:
            page.screenshot(path=screenshots / "hub-desktop-disconnected.png")
        phase = "recovered"
        expect(note).to_have_text("NodeB：Grok 已是最新版本 1.0.116。", timeout=12000)
        expect(cell).to_have_attribute("data-state", "current")
        expect(cell).not_to_have_attribute("title", re.compile("可更新到"))
        expect(button).to_be_enabled()
        if screenshots:
            page.screenshot(path=screenshots / "hub-desktop-channels.png")

        # An older node may lose the accepted task entirely when it restarts.
        phase = "lost"
        button.click()
        expect(note).to_contain_text("结果未知", timeout=12000)
        expect(button).to_be_enabled()
        assert attempts == [{"id": stable["id"]}] * 3, attempts
    finally:
        for url in (linux_url, windows_url, windows_url + "/update"):
            page.unroute(url)


def check_phone(page, base):
    page.set_viewport_size({"width": 390, "height": 844})
    page.goto(base + "/")
    open_machines(page)
    expect(page.locator("#client-matrix tbody tr")).to_have_count(2)   # NodeA and the offline NodeB
    # The matrix may scroll inside its own box; the dialog and the page never scroll sideways.
    overflow = page.evaluate("""() => [document.scrollingElement, document.querySelector('#settings-machines')]
      .map(box => box.scrollWidth - box.clientWidth)""")
    assert all(extra <= 0 for extra in overflow), overflow


def check_cache_expiry(page, base, state):
    page.set_viewport_size({"width": 1280, "height": 900})
    page.goto(base + "/")
    open_machines(page)
    version = matrix_row(page, "本机").locator('td[data-client-source="codex"] .client-version')
    expect(version).to_have_text(NEW)
    before = probe_counts(state)
    (state / "codex.version").write_text(OLD)
    page.reload()
    open_machines(page)
    expect(version).to_have_text(NEW)
    assert probe_counts(state) == before, probe_counts(state)
    print("Checking 60 s cache expiry against an external CLI version change", flush=True)
    page.wait_for_timeout(61000)
    concurrent_reads(page, base)
    page.reload()
    open_machines(page)
    expect(version).to_have_text(OLD)
    assert probe_counts(state) == {source: count + 1 for source, count in before.items()}, probe_counts(state)
    print("PASS cache expiry: one shared refresh per CLI, including missing commands", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--hub-binary", type=Path)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    args.binary = args.binary.resolve()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    hub_binary = args.hub_binary or args.binary.parent / HUB_BINARY.name
    if os.name != "posix":
        raise SystemExit("Fake CLI scripts need POSIX sh.")
    with tempfile.TemporaryDirectory(prefix="sessiondock-client-update-") as temporary, private_hosts(Path(temporary)):
        root = Path(temporary).resolve()
        for name in ["host", "ledger", "bin", "state", "hub", "home", "node-state"]:
            (root / name).mkdir(mode=0o700)
        state = root / "state"
        for name, body in [("fake-codex", FAKE_CODEX), ("fake-claude", FAKE_CLAUDE), ("missing-grok", MISSING),
                           ("curl", FAKE_CURL)]:
            (root / "bin" / name).write_text(body)
            (root / "bin" / name).chmod(0o700)
        env = {"HOME": str(root / "home"), "PATH": str(root / "bin") + ":/usr/bin:/bin", "TERM": "xterm-256color",
               "SESSIONDOCK_TEST_CLI_STATE": str(state), "SESSIONDOCK_TEST_NEW": NEW}
        launcher = {"schema": 2, "host_binary": str(args.binary.parent / "ptyhost"),
                    "host_dir": str(root / "host"), "adapters": [], "profiles": [
                        {"id": "codex-cli-v1", "source": "codex", "executable": str(root / "bin/fake-codex"),
                         "args": CODEX_ARGS, "resume_args": ["resume", "{sid}"], "env": env},
                        {"id": "claude-cli-v1", "source": "claude", "executable": str(root / "bin/fake-claude"),
                         "args": [], "env": env},
                        {"id": "grok-cli-v1", "source": "grok", "executable": str(root / "bin/missing-grok"),
                         "args": [], "env": env}]}
        configuration = root / "launcher.json"
        configuration.touch(mode=0o600)
        configuration.write_text(json.dumps(launcher))
        initialized = subprocess.run([str(args.binary), "--initialize-lifecycle", str(root / "ledger")],
                                     cwd=REPO, env={"PATH": "/usr/bin:/bin"}, capture_output=True, timeout=15)
        assert initialized.returncode == 0, initialized.stderr.decode()
        token = "t" * 40
        (root / "node.token").write_text(token + "\n")
        (root / "node.token").chmod(0o600)
        node_port = free_port()
        node_env = {"SESSIONDOCK_NODE_BIND": f"127.0.0.1:{node_port}",
                    "SESSIONDOCK_NODE_TOKEN_FILE": str(root / "node.token"),
                    "SESSIONDOCK_NODE_ID_FILE": str(root / "node.id"),
                    "SESSIONDOCK_NODE_PEERS": "127.0.0.0/8"}
        corpus = Corpus(root)
        with sync_playwright() as playwright:
            options = {"headless": True}
            if os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
                options["executable_path"] = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE"]
            browser = playwright.chromium.launch(**options)
            try:
                server = dict(host_dir=root / "host", lifecycle_dir=root / "ledger",
                              launcher_config=configuration, state_dir=root / "node-state")
                with isolated_server(corpus, args.binary, **server, extra_env=node_env) as (base, _):
                    errors = []
                    page = browser.new_page(viewport={"width": 1280, "height": 900}, color_scheme="dark")
                    page.on("pageerror", lambda error: errors.append(str(error)))

                    (state / "codex.version").write_text(OLD)
                    check_machine(page, base, state, "本机", screenshots=args.screenshots)
                    api_contract(page, base, state)
                    print("PASS local machine settings: versions, update, failure, API contract")

                    other = FakeNode("b" * 32, "NodeB")
                    hub = Hub(hub_binary, root / "hub", [SimpleNamespace(name="NodeA", port=node_port, token=token), other])
                    hub.start()
                    try:
                        hub_base = f"http://127.0.0.1:{hub.port}"
                        check_machine(page, hub_base, state, "NodeA", initial=NEW)
                        node_b = matrix_row(page, "NodeB")
                        expect(node_b.locator('td[data-client-source="claude"]')).to_have_text("无")
                        expect(node_b.locator('td[data-client-source="codex"] .client-version')).to_have_text("0.1.0")
                        # NodeB cannot infer its own channel's release from NodeA.
                        missing = node_b.locator('td[data-client-source="codex"]')
                        expect(missing).to_have_attribute("data-state", "unknown")
                        expect(missing).not_to_have_attribute("title", re.compile("可更新到"))
                        print("PASS hub matrix through the explicit node proxy, with an empty cell")
                        check_grok_channels(page, hub_base, args.screenshots)
                        print("PASS per-machine Grok channels, failed submission, polling recovery and lost receipt")

                        phone = browser.new_page(viewport={"width": 390, "height": 844}, color_scheme="light")
                        phone.on("pageerror", lambda error: errors.append(str(error)))
                        try:
                            phone.goto(hub_base + "/")
                            open_machines(phone)
                            cell = matrix_row(phone, "NodeA").locator('td[data-client-source="codex"]')
                            expect(cell.locator(".client-version")).to_have_text(NEW)
                            (state / "codex.version").write_text(OLD)
                            check_unchanged_update(phone, state, "NodeA",
                                                   args.screenshots / "hub-mobile-light.png" if args.screenshots else None)
                            shot = args.screenshots / "hub-mobile-pending.png" if args.screenshots else None
                            click_update_during_refresh(phone, hub_base, "NodeA", shot)
                            expect(phone.locator("#machine-note")).to_have_text(f"NodeA：Codex 已更新 {OLD} → {NEW}。")
                            print("PASS Hub phone: unchanged older version and successful retry")
                        finally:
                            phone.close()
                        # A machine that cannot be reached reads 离线, never 失败.
                        other.stop()
                        page.goto(hub_base + "/")
                        open_machines(page)
                        expect(matrix_row(page, "NodeB").locator("td.client-status")).to_have_text("离线", timeout=20000)
                        expect(matrix_row(page, "NodeA").locator('td[data-client-source="codex"] .client-version')).to_have_text(NEW)
                        print("PASS an unreachable machine reads 离线")
                        check_phone(page, hub_base)
                        print("PASS 390px machine row without horizontal overflow")
                    finally:
                        hub.stop()
                        other.stop()
                    check_cache_expiry(page, base, state)
                # Reuse an actual completion and simulate a crash during another update.
                records = root / "node-state" / "client-updates.json"
                saved = json.loads(records.read_text())
                assert saved["codex-cli-v1"]["ok"] and saved["claude-cli-v1"]["code"] == 3
                assert "fake-secret-value" not in records.read_text()
                saved["codex-cli-v1"] = {"running": True, "started_at": 123456, "output": ""}
                records.write_text(json.dumps(saved))
                # A failing --version can still print version-like text.
                (root / "bin" / "missing-grok").write_text("#!/bin/sh\necho grok 1.0.116 >&2\nexit 5\n")
                with isolated_server(corpus, args.binary, **server) as (base, _):
                    page.goto(base + "/")
                    open_machines(page)
                    results = page.locator("#client-results")
                    results.locator(":scope > summary").click()
                    expect(results.locator("details summary", has_text="结果未知")).to_be_visible()
                    failed = results.locator("details", has_text="Claude")
                    failed.locator("summary").click()
                    expect(failed.locator("pre")).to_contain_text("Error: network unreachable")
                    row = matrix_row(page, "本机")
                    expect(row.locator('td[data-client-source="codex"] button')).to_be_enabled()
                    expect(row.locator('td[data-client-source="grok"] button')).to_have_count(0)
                    data = page.request.get(base + "/api/clients").json()
                    clients = {c["source"]: c for c in data["clients"]}
                    assert not clients["grok"]["installed"] and not clients["grok"].get("version"), clients["grok"]
                    task = clients["codex"]["update"]
                    assert task["interrupted"] and not task["running"] and task.get("ok") is None, task
                    if args.screenshots:
                        page.screenshot(path=args.screenshots / "node-desktop-restart.png")
                    print("PASS private node restart preserves errors and marks interrupted updates unknown")
                    assert not errors, errors
            finally:
                browser.close()
    print("client_update_browser: all checks passed")


if __name__ == "__main__":
    main()
