#!/usr/bin/env python3
"""Transfer fence browser suite: DELETE path fencing and read-only SDK POST passthrough.

Exercises a real Hub + two loopback nodes in Chromium while a transfer is
frozen before manifest export:
- DELETE /api/session/{uid} is blocked with 409 move_session_locked on Node
  direct (public + authenticated ports), Hub default route, and Hub explicit
  node route (/api/nodes/<nid>/api/session/{local_uid}).
- Read-only SDK POST routes carrying the frozen UID (models, usage, billing,
  agents, commands, rewind_points, swarm_board, codex turns & goal/get) bypass
  the mutation fence on both Node and Hub.
- Canceling the transfer releases the fence and allows DELETE to trash the file.
"""

import argparse
from contextlib import ExitStack
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import tempfile
import threading
import time
from types import SimpleNamespace
from urllib.parse import quote

from playwright.sync_api import expect, sync_playwright

from browser_runtime import launch_chromium
from history_fixtures import BINARY, Corpus, claude_row, isolated_server
from hub_fixtures import Hub, free_port, scoped
from node_auth_fixtures import GOOD, TOKEN, node_env
from transfer_ui import select_target


READONLY_SDK_POSTS = (
    ("/api/native-sdk/models", lambda uid: {"source": "claude", "uid": uid}),
    ("/api/native-sdk/usage", lambda uid: {"uid": uid}),
    ("/api/native-sdk/billing", lambda uid: {"uid": uid}),
    ("/api/native-sdk/agents", lambda uid: {"uid": uid}),
    ("/api/native-sdk/commands", lambda uid: {"uid": uid}),
    ("/api/native-sdk/rewind_points", lambda uid: {"uid": uid}),
    ("/api/native-sdk/swarm_board", lambda uid: {"uid": uid}),
    ("/api/codex-sdk/turns", lambda uid: {"uid": uid}),
    ("/api/codex-sdk/goal/get", lambda uid: {"uid": uid}),
)


def assert_locked(resp, label):
    body = {}
    try:
        body = resp.json()
    except Exception:
        pass
    assert resp.status == 409 and body.get("code") == "move_session_locked", (
        label,
        resp.status,
        resp.text(),
    )


def assert_not_fenced(resp, label):
    body = {}
    try:
        body = resp.json()
    except Exception:
        pass
    assert not (resp.status == 409 and body.get("code") == "move_session_locked"), (
        label,
        resp.status,
        resp.text(),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    hub_binary = binary.with_name("sessiondock-hub").resolve(strict=True)

    with tempfile.TemporaryDirectory(prefix="sessiondock-transfer-fence-") as tmp, \
            sync_playwright() as pw, ExitStack() as stack:
        root = Path(tmp)
        work = root / "workspace"
        work.mkdir()
        source = Corpus(root / "source")
        target = Corpus(root / "target")
        for corpus in (source, target):
            for sub in ("state", "proc", "ids", "trash"):
                (corpus.root / sub).mkdir(parents=True, exist_ok=True)
            (corpus.root / "proc/stat").write_text("btime 1700000000\n")

        sid = "11111111-1111-4111-8111-111111111111"
        other_sid = "22222222-2222-4222-8222-222222222222"
        source.put(
            sid,
            "claude",
            [
                claude_row(sid, "user", "u1", None, "Fence protected question", cwd=str(work)),
                claude_row(sid, "assistant", "a1", "u1", "Fence protected answer", cwd=str(work)),
            ],
            [],
        )
        source.put(
            other_sid,
            "claude",
            [
                claude_row(other_sid, "user", "u2", None, "Unrelated question", cwd=str(work)),
                claude_row(other_sid, "assistant", "a2", "u2", "Unrelated answer", cwd=str(work)),
            ],
            [],
        )
        local_uid = source.uid(sid)
        other_uid = source.uid(other_sid)

        real_source_port = free_port()
        blocked = threading.Event()
        release = threading.Event()
        hold_manifest = {"active": True}

        class PauseProxy(BaseHTTPRequestHandler):
            def log_message(self, *fmt):
                pass

            def do_GET(self):
                self.forward()

            def do_POST(self):
                self.forward()

            def do_DELETE(self):
                self.forward()

            def forward(self):
                length = int(self.headers.get("Content-Length", "0"))
                body = self.rfile.read(length) if length else b""
                if hold_manifest["active"] and self.path.endswith("/api/session/transfer/manifest"):
                    blocked.set()
                    release.wait(120)
                conn = http.client.HTTPConnection("127.0.0.1", real_source_port, timeout=30)
                try:
                    headers = {
                        k: v
                        for k, v in self.headers.items()
                        if k.lower() not in ("host", "connection")
                    }
                    conn.request(self.command, self.path, body=body, headers=headers)
                    resp = conn.getresponse()
                    data = resp.read()
                    self.send_response(resp.status)
                    for k, v in resp.getheaders():
                        if k.lower() not in ("transfer-encoding", "content-length", "connection"):
                            self.send_header(k, v)
                    self.send_header("Content-Length", str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                except (BrokenPipeError, ConnectionResetError, http.client.RemoteDisconnected):
                    pass
                finally:
                    conn.close()

        proxy = ThreadingHTTPServer(("127.0.0.1", 0), PauseProxy)
        proxy.daemon_threads = True
        threading.Thread(target=proxy.serve_forever, daemon=True).start()
        stack.callback(proxy.server_close)
        stack.callback(proxy.shutdown)
        stack.callback(release.set)

        node_a = SimpleNamespace(name="SourceNode", nid="a" * 32, port=proxy.server_port, token=TOKEN)
        node_b = SimpleNamespace(name="TargetNode", nid="b" * 32, port=free_port(), token=TOKEN)
        (source.root / "ids/node-id").write_text(node_a.nid + "\n")
        (target.root / "ids/node-id").write_text(node_b.nid + "\n")

        env_a = {
            **node_env(source.root, real_source_port, "127.0.0.0/8"),
            "SESSIONDOCK_PROC_ROOT": str(source.root / "proc"),
        }
        env_b = {
            **node_env(target.root, node_b.port, "127.0.0.0/8"),
            "SESSIONDOCK_PROC_ROOT": str(target.root / "proc"),
        }
        source_ui, _ = stack.enter_context(
            isolated_server(
                source,
                binary,
                state_dir=source.root / "state",
                trash_dir=source.root / "trash",
                extra_env=env_a,
            )
        )
        stack.enter_context(
            isolated_server(
                target,
                binary,
                state_dir=target.root / "state",
                trash_dir=target.root / "trash",
                extra_env=env_b,
            )
        )
        hub_root = root / "hub"
        hub_root.mkdir()
        hub = Hub(hub_binary, hub_root, [node_a, node_b])
        hub.start()
        stack.callback(hub.stop)
        hub_url = f"http://127.0.0.1:{hub.port}"
        scoped_uid = scoped(node_a.nid, local_uid)

        browser = launch_chromium(pw)
        stack.callback(browser.close)
        context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
        stack.callback(context.close)
        page = context.new_page()
        page.set_default_timeout(20000)

        page.goto(hub_url, wait_until="networkidle")
        row = page.locator(f'#side .item[data-uid="{scoped_uid}"]')
        expect(row).to_be_visible()
        row.click(button="right")
        page.locator('#item-menu [data-act="clone"]').click()
        dialog = page.locator("#clone-group-dialog")
        expect(dialog.locator(".transfer-tree input[data-uid]").first).to_be_attached()
        select_target(dialog, node_b.nid)
        expect(dialog.locator(".clone-confirm")).to_be_enabled()
        with page.expect_response("**/api/session/transfer/start") as accepted:
            dialog.locator(".clone-confirm").click()
        assert accepted.value.status == 202, accepted.value.text()
        operation_id = accepted.value.json()["request"]["operation_id"]
        assert blocked.wait(15), "transfer never reached manifest pause after freeze"

        # Wait until both Hub and Node report the session frozen.
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            hub_frozen = page.request.get(hub_url + "/api/session/frozen").json()["uids"]
            node_frozen = page.request.get(source_ui + "/api/session/frozen").json()["uids"]
            if scoped_uid in hub_frozen and local_uid in node_frozen:
                break
            time.sleep(0.1)
        assert scoped_uid in hub_frozen and local_uid in node_frozen, (hub_frozen, node_frozen)

        # Close dialog (does not cancel background transfer) and verify UI fence state.
        dialog.locator(".clone-cancel").click()
        expect(dialog).not_to_be_visible()
        row.click(button="right")
        expect(page.locator('#item-menu [data-act="clone"]')).to_have_attribute("aria-disabled", "true")
        page.locator("#item-menu").press("Escape")
        row.click()
        expect(page.locator("#msgs")).to_contain_text("Fence protected answer")
        if not page.locator("#a-session-action").is_visible():
            page.locator("#a-more").click()
        expect(page.locator("#a-session-action")).to_have_attribute("aria-disabled", "true")
        page.keyboard.press("Escape")

        # H10: DELETE /api/session/{uid} must be blocked on Node direct and Hub routes.
        encoded_local = quote(local_uid, safe="")
        encoded_scoped = quote(scoped_uid, safe="")
        for label, url, headers in (
            ("node-public", f"{source_ui}/api/session/{encoded_local}", {}),
            ("node-auth", f"http://127.0.0.1:{real_source_port}/api/session/{encoded_local}", GOOD),
            ("hub-default", f"{hub_url}/api/session/{encoded_scoped}", {}),
            ("hub-explicit", f"{hub_url}/api/nodes/{node_a.nid}/api/session/{encoded_local}", {}),
        ):
            resp = page.request.delete(url, headers=headers, timeout=5000)
            assert_locked(resp, f"DELETE {label}")
        assert source.paths[sid].is_file(), "frozen native session file must stay untouched"

        # Control check: unrelated session remains mutable on Node.
        ok_star = page.request.post(
            source_ui + "/api/session/star", data={"uid": other_uid, "starred": True}
        )
        assert ok_star.ok, ok_star.text()

        # #9 L1: Read-only SDK POST routes carrying the frozen UID must pass the fence.
        for path, make_body in READONLY_SDK_POSTS:
            node_resp = page.request.post(source_ui + path, data=make_body(local_uid), timeout=5000)
            assert_not_fenced(node_resp, f"node {path}")
            hub_resp = page.request.post(hub_url + path, data=make_body(scoped_uid), timeout=5000)
            assert_not_fenced(hub_resp, f"hub {path}")
        print(
            "PASS frozen DELETE /api/session/{uid} blocked (node + hub + explicit node) and read-only SDK POSTs pass",
            flush=True,
        )

        # Cancel transfer, release pause, wait for fence release, then DELETE succeeds.
        cancel = page.request.post(
            hub_url + "/api/session/transfer/cancel",
            data={"operation_id": operation_id, "uid": scoped_uid, "target_node": node_b.nid},
        )
        assert cancel.ok, cancel.text()
        hold_manifest["active"] = False
        release.set()
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            hub_frozen = page.request.get(hub_url + "/api/session/frozen").json()["uids"]
            node_frozen = page.request.get(source_ui + "/api/session/frozen").json()["uids"]
            if not hub_frozen and not node_frozen:
                break
            time.sleep(0.15)
        assert not hub_frozen and not node_frozen, (hub_frozen, node_frozen)

        deleted = page.request.delete(f"{hub_url}/api/session/{encoded_scoped}", timeout=10000)
        assert deleted.status == 200, deleted.text()
        assert not source.paths[sid].exists(), "unfrozen session should move to trash"
        print("PASS transfer_fence_browser: fence release restores DELETE /api/session/{uid}", flush=True)


if __name__ == "__main__":
    main()
