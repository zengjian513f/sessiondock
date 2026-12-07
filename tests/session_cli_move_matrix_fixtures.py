"""CLI move across distinct filesystems with identical private native-root paths."""

import json
import tempfile
from contextlib import ExitStack
from pathlib import Path
from types import SimpleNamespace
from urllib.parse import urlencode

from playwright.sync_api import expect

from droid_sdk_fixtures import native_records, project_key
from grok_sdk_fixtures import GrokFixture
from history_fixtures import claude_row, encoded, isolated_server
from hub_fixtures import Hub, free_port
from node_auth_fixtures import TOKEN, node_env
from session_bundle_browser import Peer
from session_cli_catalog_matrix_fixtures import _cmd, _until
from session_cli_options_fixtures import record_case
from session_selected_move_browser import corpus_at
from session_transfer_browser import ident


def _seed(source):
    cwd = source.root / "workspace"
    histories = {"codex": (ident(1), source.paths["1"], "会话 1 的独立历史")}

    sid = ident(2)
    text = "Original Claude answer on the source"
    source.put(
        sid,
        "claude",
        [
            claude_row(sid, "user", ident(20), None, "source question", cwd=str(cwd)),
            claude_row(sid, "assistant", ident(21), ident(20), text, cwd=str(cwd)),
        ],
        [],
    )
    histories["claude"] = (sid, source.paths[sid], text)

    sid = ident(3)
    text = "Original Grok answer on the source"
    directory = source.root / "grok" / "project" / sid
    directory.mkdir(parents=True)
    GrokFixture.write_summary(directory, sid, str(cwd), "Cross-machine Grok history")
    path = directory / "chat_history.jsonl"
    path.write_bytes(
        encoded({"type": "user", "content": "source question"})
        + encoded({"type": "assistant", "content": text})
    )
    histories["grok"] = (sid, path, text)

    sid = ident(4)
    text = "Original Droid answer on the source"
    directory = source.root / "factory" / "sessions" / project_key(cwd)
    directory.mkdir(parents=True)
    path = directory / (sid + ".jsonl")
    path.write_bytes(b"".join(encoded(r) for r in native_records(sid, cwd, [("source question", text)])))
    histories["droid"] = (sid, path, text)
    return histories


def check_move_matrix(browser, binary, peer_host):
    binary = Path(binary).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="sd-cli-move-matrix-") as tmp, ExitStack() as stack:
        home = Path(tmp)
        corpus = corpus_at(home / "source", 1)
        histories = _seed(corpus)
        nodes = [
            SimpleNamespace(name=name, nid=key * 32, port=free_port(), token=TOKEN)
            for name, key in (("Source", "a"), ("Destination", "b"))
        ]
        source, target = nodes
        (corpus.root / "ids/node-id").write_text(source.nid + "\n")
        roots = {s: str(corpus.root / s) for s in ("claude", "codex", "grok")}
        roots["droid"] = str(corpus.root / "factory/sessions")
        peer = Peer(peer_host, home, corpus, roots, target, binary)
        stack.callback(peer.close)
        peer.call("start")
        env = node_env(corpus.root, source.port, "127.0.0.0/8")
        env.update({f"SESSIONDOCK_{s.upper()}_ROOT": path for s, path in roots.items()})
        env["SESSIONDOCK_PROC_ROOT"] = str(corpus.root / "proc")
        local, _ = stack.enter_context(
            isolated_server(
                corpus,
                binary,
                state_dir=corpus.root / "state",
                trash_dir=corpus.root / "trash",
                extra_env=env,
            )
        )
        hub_root = home / "hub"
        hub_root.mkdir()
        hub = Hub(binary.with_name("sessiondock-hub"), hub_root, nodes)
        hub.start()
        stack.callback(hub.stop)
        hub_url = f"http://127.0.0.1:{hub.port}"
        context = browser.new_context(service_workers="block")
        stack.callback(context.close)
        page = context.new_page()
        page.goto(hub_url, wait_until="domcontentloaded")
        for kind, (sid, path, text) in histories.items():

            def cmd(*args):
                result = _cmd(binary, hub_url, local, home, *args)
                record_case(kind, args)
                return result

            original = path.read_bytes()
            origin = cmd("resolve", "--node", source.nid, "--source", kind, "--sid", sid)["session"]
            uid = origin["uid"]
            page.locator(f'#side .item[data-uid="{uid}"]').click()
            expect(page.get_by_text(text, exact=True)).to_be_visible()
            plan = cmd("move", uid, "--to", target.name, "--plan", "--members", uid)
            assert [r["uid"] for r in plan["sessions"]] == [uid], plan
            if kind == "codex":
                # Wait on the private source journal. Polling CLI status would
                # explicitly renew the unsubmitted preview's idle lease.
                expired = plan["operation_id"]
                journal = corpus.root / "state/transfers" / expired / "operation.json"
                _until(lambda: json.loads(journal.read_text()),
                       lambda op: op["phase"] == "aborted", "preview expiry", seconds=90)
                for action in ("--apply", "--status"):
                    reason = _cmd(binary, hub_url, local, home, "move", uid, "--to", target.name,
                                  action, "--operation-id", expired, error=True)
                    assert "60 秒" in reason and "重新生成" in reason, reason
                assert not (hub_root / "transfers" / (expired + ".json")).exists()
                expect(page.get_by_text(text, exact=True)).to_be_visible()
                plan = cmd("move", uid, "--to", target.name, "--plan", "--members", uid)
                assert plan["operation_id"] != expired
            operation = plan["operation_id"]

            def move(action):
                return cmd("move", uid, "--to", target.name, action, "--operation-id", operation)

            submitted = move("--apply")
            assert submitted["request"]["operation_id"] == operation, submitted
            done = _until(
                lambda: move("--status"),
                lambda r: r["phase"] in ("complete", "cleanup_pending", "failed", "aborted"),
                "cross-machine move",
                seconds=75,
            )
            assert done["phase"] == "complete", done
            public_sid = f"{kind}:{source.nid}~{sid}"
            record_link = "?" + urlencode({"sid": f"{kind}:{sid}", "node": source.nid, "record": origin["record"]})
            for reference in (public_sid, record_link):
                for action in ("--status", "--apply"):
                    retry = _cmd(binary, hub_url, local, home, "move", reference, "--to", target.name,
                                 action, "--operation-id", operation, legacy=False)
                    assert retry["phase"] == "complete", retry
            other_sid = f"{kind}:{source.nid}~unrelated"
            error = _cmd(binary, hub_url, local, home, "move", other_sid, "--to", target.name,
                         "--status", "--operation-id", operation, error=True, legacy=False)
            assert "move_conflict" in error, error
            target_uid = done["result"]["target_uid"]
            assert target_uid.startswith(f"{kind}:{target.nid}~"), done
            assert not path.exists() and peer.read(path) == original
            assert all(
                r["uid"] != uid
                for r in cmd("list", "--source", kind, "--node", source.nid, "--force")["sessions"]
            )
            assert (
                cmd("resolve", "--source", kind, "--sid", sid, "--node", target.nid)["session"]["uid"]
                == target_uid
            )
            assert text in json.dumps(cmd("history", target_uid)["messages"], ensure_ascii=False)
            page.reload(wait_until="domcontentloaded")
            page.locator(f'#side .item[data-uid="{target_uid}"]').click()
            expect(page.get_by_text(text, exact=True)).to_be_visible()
            expect(page.locator(f'#side .item[data-uid="{uid}"]')).to_have_count(0)
            print(
                f"PASS {kind} CLI move --plan --members, --apply, --status and verified original bytes on peer",
                flush=True,
            )
