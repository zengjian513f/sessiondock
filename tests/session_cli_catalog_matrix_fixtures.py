"""Exercise catalog, terminal and trash commands via a private Hub and native-format histories."""

# run_validation: skip

from contextlib import ExitStack, contextmanager
import json
import os
import pty
import select
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from types import SimpleNamespace

from playwright.sync_api import expect
from agy_delete_fixtures import FAKE as AGY_PICKER
from agy_sdk_fixtures import AgyFixture, TITLE as AGY_TITLE
from history_fixtures import BINARY, REPO, Corpus, codex_message, codex_row, encoded, isolated_server
from hub_fixtures import Hub, free_port
from node_auth_fixtures import TOKEN, node_env
from opencode_sdk_fixtures import FakeOpenCode
from private_hosts import private_hosts
from sdk_start_stop_fixtures import provider
from send_browser import initialize
from resource_probe_browser import Collector
from session_cli_options_fixtures import check_node_routing, record_case
from session_selected_move_browser import corpus_at
from terminal_browser import SHELL_SCRIPT

SOURCES = ("codex", "claude", "grok", "opencode", "kiro", "agy", "droid", "codebuddy")
MOVE_SOURCES = ("codex", "claude", "grok", "droid", "agy")
TREE_DELETE_SOURCES = ("codex", "claude", "grok", "droid", "codebuddy", "omp")
PERMANENT = ("agy", "kiro", "opencode")
NEEDLES = {
    "codex": "catalog matrix question",
    "claude": "earlier synthetic Claude prompt",
    "grok": "Grok earlier synthetic answer",
    "opencode": "SDK native history",
    "kiro": "Explain Kiro V3 ACP architecture",
    "agy": "earlier user",
    "droid": "earlier Droid prompt",
    "codebuddy": "earlier synthetic CodeBuddy prompt",
}
ROOT_SID = "10000000-0000-4000-8000-000000000001"
CODEX_SID = "619ab056-e5bb-4485-a354-1702d8380640"


def _cmd(binary, hub, local, home, *args, error=False, legacy=True):
    process = subprocess.run(
        [str(binary), "--hub", hub, "--json", *args],
        env={"PATH": os.defpath, "HOME": str(home), "SESSIONDOCK_LOCAL_URL": local, "SESSIONDOCK_IDENTITY": "legacy" if legacy else "sid"},
        capture_output=True,
        text=True,
        timeout=45,
    )
    if error:
        assert process.returncode, (args, process.stdout)
        return process.stderr + process.stdout
    assert process.returncode == 0, (args, process.stderr, process.stdout)
    return json.loads(process.stdout)


def _until(read, accepts, label, seconds=20):
    deadline = time.monotonic() + seconds
    while True:
        value = read()
        if accepts(value):
            return value
        assert time.monotonic() < deadline, (label, value)
        time.sleep(0.15)


def _ptyhost_binary(binary):
    for candidate in (binary.with_name("ptyhost"), REPO / "target/release/ptyhost", REPO / "target/debug/ptyhost"):
        if candidate.is_file():
            return candidate
    return REPO / "target/debug/ptyhost"


@contextmanager
def _picker_node(source, root, binary, env, pty_argv=None):
    """Preserve native SDK discovery; the delete helper gets the source's picker/API fixture."""
    host_binary = _ptyhost_binary(binary)
    with private_hosts(root, ("host",)), ExitStack() as stack:
        for name in ("claude", "codex", "grok", "state", "proc", "host"):
            (root / name).mkdir(exist_ok=True)
        (root / "proc/stat").write_text("btime 1700000000\n")
        if source == "agy":
            peer = AgyFixture(root, host_binary)
            profile = json.loads(peer.launcher.read_text())["profiles"][0]
            platform = peer.extra_env
            picker = root / "delete-picker.py"
            picker.write_text(
                AGY_PICKER.replace("Review Closed Research Reports · 同名 Agy 会话", AGY_TITLE)
            )
            profile["env"].update(DELETE_NATIVE=str(peer.native), DELETE_LOG=str(root / "delete-log.jsonl"))
        else:
            peer = stack.enter_context(FakeOpenCode(root))
            profile = peer.profile()
            platform = {
                "SESSIONDOCK_OPENCODE_DB": str(peer.db),
                "SESSIONDOCK_OPENCODE_ROOT": str(root / "mirror"),
            }
            profile["env"]["SESSIONDOCK_TEST_OPENCODE_DB"] = str(peer.db)

        pty_argv = pty_argv or ["/bin/sh", "-c", SHELL_SCRIPT]
        helper = root / "catalog-launcher.py"
        helper.write_text(
            "import json, os, sys\nfrom pathlib import Path\n"
            + (
                f'if sys.argv[1:3] == ["api","session.create"]: Path({str(root/"opencode-created.json")!r}).write_text(json.dumps(sys.argv[1:]))\n'
                if source == "opencode"
                else ""
            )
            + (
                f'if (os.isatty(0) or sys.argv[1:3] == ["conversations", "clean"]) and Path({str(root/"deleting")!r}).exists(): os.execv(sys.executable, [sys.executable,{str(picker)!r},*sys.argv[1:]])\n'
                if source == "agy"
                else f'if sys.argv[1:3] == ["api","session.create"] or Path({str(root/"deleting")!r}).exists() and sys.argv[1:3] in (["api","session.remove"],["api","session.get"]): os.execv(sys.executable, [sys.executable,{str(REPO/"tests/fake_opencode_composer.py")!r},*sys.argv[1:]])\n'
            )
            + f"if os.isatty(0): os.execv({pty_argv[0]!r}, [*{pty_argv!r}, *sys.argv[1:]])\n"
            + f'os.execv({profile["executable"]!r}, [*{[profile["executable"], *profile["args"]]!r},*sys.argv[1:]])\n'
        )
        profile.update(executable=sys.executable, args=[str(helper)])
        launcher = root / "catalog-launcher.json"
        launcher.write_text(
            json.dumps(
                {
                    "schema": 2,
                    "host_binary": str(host_binary),
                    "host_dir": str(root / "host"),
                    "profiles": [profile],
                }
            )
        )
        initialize("--initialize-lifecycle", root / "catalog-ledger", binary)
        auth = node_env(root, free_port(), "127.0.0.0/8")
        with isolated_server(
            Corpus(root),
            binary,
            host_dir=root / "host",
            state_dir=root / "state",
            lifecycle_dir=root / "catalog-ledger",
            launcher_config=launcher,
            extra_env={
                **platform,
                "SESSIONDOCK_PROC_ROOT": str(root / "proc"),
                "SESSIONDOCK_NATIVE_SDKS": "auto",
                **auth,
                **env,
            },
        ) as (base, _):
            yield base, peer, auth


def _terminal(binary, hub, local, home, uid, *options):
    master, slave = pty.openpty()
    with ExitStack() as stack:
        stack.callback(os.close, slave)
        stack.callback(os.close, master)
        proc = subprocess.Popen(
            [str(binary), "--hub", hub, "terminal", uid, *options],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env={
                "HOME": str(home),
                "PATH": os.defpath,
                "TERM": "xterm-256color",
                "SESSIONDOCK_LOCAL_URL": local,
            },
        )

        def cleanup():
            if proc.poll() is None:
                proc.kill()
            proc.wait()

        stack.callback(cleanup)
        received = bytearray()

        def read(marker):
            deadline = time.monotonic() + 15
            while marker not in received:
                remaining = deadline - time.monotonic()
                assert remaining > 0 and proc.poll() is None, (uid, bytes(received[-600:]))
                if select.select([master], [], [], min(remaining, 0.25))[0]:
                    received.extend(os.read(master, 8192))

        read("已连接终端".encode())
        read(b"RS_SHELL_READY")
        os.write(master, b"ping\r")
        read(b"RS_PING_OK")
        os.write(master, b"\x1d")
        assert proc.wait(10) == 0


def _read_catalog(cmd, page, source, uid, sid, owner, dest):
    check_node_routing(cmd, source, uid)
    find_row = lambda result: next((r for r in result if r["uid"] == uid), None)
    assert cmd("resolve", "--node", owner, "--source", source, "--sid", sid)["session"]["uid"] == uid
    history = _until(
        lambda: cmd("history", uid), lambda r: bool(r["messages"]), "native history projection"
    )
    assert history["meta"]["sid"] == sid and NEEDLES[source] in json.dumps(
        history["messages"], ensure_ascii=False
    ), (sid, history["meta"].get("sid"), history["messages"])
    assert cmd("history", uid, "--start", "0")["end"] == history["end"]
    short = cmd("history", uid, "--limit", "1")
    assert len(short["messages"]) == 1 and short["page"]["start"] == 0, short
    continuation = short["page"]["next"]
    assert continuation, short
    second = cmd("history", uid, "--cursor", continuation, "--limit", "1")
    assert second["page"]["start"] == short["page"]["end"] and len(second["messages"]) == 1, second
    bad_agent = "absent-agent-outside-this-session"
    for args in (
        ("history", uid, "--agent", bad_agent),
        ("watch", uid, "--agent", bad_agent, "--mode", "cli", "--once", "--timeout", "4"),
    ):
        rejected = cmd(*args, error=True)
        assert "子代理" in rejected or "子会话按自身的 UID" in rejected, rejected

    scoped = cmd(
        "list",
        "--node",
        owner,
        "--agent",
        source,
        "--project",
        history["meta"]["cwd"],
        "--since",
        "1970-01-01",
    )
    assert find_row(scoped["sessions"]), (uid, scoped)
    assert cmd("resolve", uid)["session"]["uid"] == uid
    watch = cmd("watch", uid, "--once", "--timeout", "8", "--mode", "cli")
    assert watch["meta"]["sid"] == sid and watch["end"] == history["end"]
    found = cmd(
        "search",
        NEEDLES[source],
        "--source",
        source,
        "--node",
        owner,
        "--regex",
        "--word",
        "--case",
        "--limit",
        "10",
    )
    assert find_row(found["results"]), (source, found)
    public = cmd("search", NEEDLES[source], "--node", owner, "--source", source, legacy=False)
    assert any(r["sid"] == sid and "uid" not in r for r in public["results"]), (source, public)
    status = cmd("status", uid)
    assert status["uid"] == uid and isinstance(status["sdk"], bool)
    mismatch = cmd("status", uid, "--node", dest, error=True)
    assert "不一致" in mismatch, mismatch
    for mode in ("cli", "sdk"):
        directory = (
            ("--cwd", history["meta"]["cwd"])
            if mode == "sdk" and source not in ("codex", "kiro", "agy")
            else ()
        )
        models = cmd("models", "--node", owner, "--source", source, "--mode", mode, *directory)
        raw = models.get("raw", models)
        assert isinstance(raw, dict) and any(
            k in raw for k in ("data", "models", "available_models", "availableModels")
        ), (source, mode, models)
    for scope in ("inclusive", "direct"):
        sampled = cmd("resources", uid, "--scope", scope)
        metrics = sampled["totals"]["metrics"]
        assert (
            any(n["node_id"] == owner for n in sampled["nodes"]) and metrics["cpu_cores"]["value"] == 2
        ), sampled
        assert (
            metrics["process_count"]["value"] == 1 and metrics["memory_pss_bytes"]["value"] == 32 * 1024**2
        ), sampled
    link = cmd("terminal", uid, "--link")
    assert sid in link["url"] and owner in link["url"], link
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    expect(page.locator("#session-content-view")).to_contain_text(NEEDLES[source], timeout=20000)


def _metadata(cmd, page, uid, owner, parent):
    new_group = "CLI matrix"
    assert cmd("group", uid, new_group)["group"] == new_group
    assert cmd("group", uid)["group"] == new_group
    assert cmd("group", uid, "--clear")["group"] is None
    assert cmd("star", uid)["starred"] is True
    page.reload(wait_until="domcontentloaded")
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    expect(page.locator("#a-star")).to_have_attribute("aria-pressed", "true")
    assert cmd("unstar", uid)["starred"] is False
    cmd("parent", uid, parent, "--node", owner)
    assert cmd("parent", uid)["nest_parent"]["sid"] == ROOT_SID
    assert any(row["uid"] == uid and row["parent_uid"] == parent for row in cmd("tree", parent)["sessions"])
    cmd("parent", uid, "--clear")
    assert cmd("parent", uid)["nest_parent"] is None


def _run_controls(cmd, page, binary, hub, local, root, source, uid, parent):
    assert "instance" in cmd("freeze", uid, error=True)
    opened = cmd("resume", uid, "--mode", "cli")
    instance = opened["instance_id"]
    assert "instance" in cmd("freeze", uid, "--instance-id", "incorrect-instance", error=True)
    _terminal(binary, hub, local, root, uid)
    record_case(source, ("terminal", uid))
    _terminal(binary, hub, local, root, uid, "--force")
    record_case(source, ("terminal", uid, "--force"))
    _until(
        lambda: cmd("list", "--active", "--source", source)["sessions"],
        lambda rows: any(r["uid"] == uid for r in rows),
        "active terminal",
    )
    frozen = cmd("freeze", uid, "--instance-id", instance)
    assert (
        frozen["frozen"] is True and frozen["process_count"] > 0 and frozen["instance_id"] == instance
    ), frozen
    page.reload(wait_until="domcontentloaded")
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    expect(page.locator("#session-freeze-overlay")).to_be_visible(timeout=15000)
    thaw = cmd("thaw", uid, "--instance-id", instance)
    assert thaw["frozen"] is False and thaw["instance_id"] == instance
    stopped = cmd("stop", uid, "--mode", "cli", "--confirm")
    assert stopped["stopped"] is True and stopped["instance_id"] == instance, stopped
    assert "instance" in cmd("freeze", uid, error=True)
    reopened = cmd("resume", uid, "--mode", "cli")
    cmd("parent", uid, parent)
    tree = cmd("stop", parent, "--tree", "--confirm")
    result = next(r for r in tree["results"] if r["uid"] == uid)
    assert result["state"] == "stopped" and reopened["instance_id"] in json.dumps(result), result
    assert "instance" in cmd("freeze", uid, error=True)
    cmd("parent", uid, "--clear")


def _archive(cmd, source, root, uid, owner, dest):
    def trash():
        return cmd("trash", "list", "--node", owner)["items"]

    def inventory():
        return cmd("list", "--node", owner, "--source", source, "--force")["sessions"]

    if source in MOVE_SOURCES:
        plan = cmd("move", uid, "--plan", "--to", dest)
        assert (
            plan["mode"] == "move"
            and plan["new_ids"] is False
            and any(r["uid"] == uid for r in plan["sessions"])
        )
        operation = ("--operation-id", plan["operation_id"], "--to", dest)
        assert cmd("move", uid, "--status", *operation)["phase"] == "planned"
        assert cmd("move", uid, "--cancel", *operation)["phase"] == "aborted"
    else:
        assert "no selectable sessions" in cmd("move", uid, "--plan", "--to", dest, error=True)
        explicit = cmd("move", uid, "--plan", "--members", uid, "--to", dest, error=True)
        assert "move_group_unsupported" in explicit, explicit
    if source in TREE_DELETE_SOURCES:
        preview = cmd("delete", uid, "--tree")
        args = ("--tree", "--request-id", preview["request_id"])
        members = ",".join(preview["members"])
        assert uid in preview["members"] and preview["file_count"] > 0
        public_ref = cmd("resolve", uid, legacy=False)["session"]["ref"]
        public_plan = cmd("delete", public_ref, "--tree", "--request-id", preview["request_id"], legacy=False)
        assert public_plan["members"] and all(public_plan["members"]) and uid not in public_plan["members"], public_plan
        cmd("delete", public_ref, *args, "--confirm", "--members", ",".join(public_plan["members"]), legacy=False)
        result = _until(
            lambda: cmd("delete", uid, *args, "--status"), lambda r: r["phase"] == "complete", "delete tree"
        )
        entry = next(item for item in trash() if item["id"].endswith("tree-" + preview["request_id"]))
        assert result["deleted"] and cmd("trash", "restore", entry["id"])["ok"]
        assert cmd("delete", uid, *args, "--confirm", "--members", members)["phase"] == "complete"
    else:
        assert "tree_incomplete" in cmd(
            "delete", uid, "--tree", "--request-id", "unsupported-tree-catalog", error=True
        )
        # A rejected preview produces no operation/receipt to submit, cancel or poll.
    preview = cmd("delete", uid)
    assert preview["effect"] == (
        {"opencode": "permanent_with_native_children", "agy": "permanent", "kiro": "permanent"}.get(
            source, "trash"
        )
    )
    assert any(r["uid"] == uid for r in inventory())
    (root / "deleting").touch()
    deletion = cmd("delete", uid, "--confirm")
    assert len(deletion["deleted"]) == 1 and deletion["deleted"][0]["uid"] == uid, deletion
    _until(inventory, lambda rows: all(row["uid"] != uid for row in rows), "deleted UID still listed")
    if source in PERMANENT:
        assert not any(entry["uid"] == uid for entry in trash())
        return
    entry = next(e for e in trash() if e["uid"] == uid)
    assert cmd("trash", "restore", entry["id"])["ok"]
    _until(inventory, lambda rows: any(row["uid"] == uid for row in rows), "restored UID missing")
    if source == "codex":
        row = next(r for r in inventory() if r["uid"] == uid)
        path = Path(row["path"])
        child_sid = "4ce3727d-29fb-4565-afeb-0ca17d17f619"
        child_path = path.parent / f"rollout-2026-10-18T13-00-00-{child_sid}.jsonl"
        meta = {
            "id": child_sid,
            "cwd": row["cwd"],
            "timestamp": "2026-10-18T13:00:00Z",
            "forked_from_id": row["sid"],
            "history_base": {"thread_id": row["sid"], "end_byte_offset": path.stat().st_size},
        }
        child_path.write_bytes(
            encoded(codex_row("session_meta", meta))
            + encoded(codex_message("user", "dependent child history"))
        )
        child = _until(
            inventory, lambda rows: any(r["sid"] == child_sid for r in rows), "native fork missing"
        )
        child_uid = next(r["uid"] for r in child if r["sid"] == child_sid)
    cmd("delete", uid, "--confirm")
    entry = next(e for e in trash() if e["uid"] == uid)
    purge = cmd("trash", "purge", entry["id"])
    if source == "codex":
        assert set(purge["uids"]) == {uid, child_uid}, purge
    rejected = cmd("trash", "purge", entry["id"], "--confirm", "--members", uid, error=True)
    assert "cascade changed" in rejected and any(e["id"] == entry["id"] for e in trash()), rejected
    modern_purge = cmd("trash", "purge", entry["id"], legacy=False)
    assert len(modern_purge["sids"]) == len(purge["uids"]) and all(modern_purge["sids"]), modern_purge
    modern_members = ("--members", ",".join(modern_purge["sids"])) if modern_purge["sids"] else ()
    assert cmd("trash", "purge", entry["id"], "--confirm", *modern_members, legacy=False)["removed"] == 1
    assert all(e["id"] != entry["id"] for e in trash())


def _check_child_history(cmd, page, source, peer, uid, node):
    from session_cli_sdk_options_fixtures import check_readonly_children
    from unittest.mock import patch

    selected = []

    def on_node(*args, succeeds=True):
        result = cmd(*args, "--node", node, error=not succeeds)
        if args[0] == "history" and "--agent" in args and succeeds:
            selected.append(args[args.index("--agent") + 1])
        return result

    if source in ("kiro", "codebuddy"):
        on_node("resume", uid, "--mode", "sdk")
    # Claude's fixture records the local UID. Its Hub form includes the node.
    with patch.object(peer, "uid", uid, create=True):
        check_readonly_children(on_node, source, peer, uid)
    if source in ("kiro", "codebuddy"):
        on_node("stop", uid, "--mode", "sdk", "--confirm")

    marker = {
        "claude": "Native Claude child only",
        "codebuddy": "Synthetic experiment",
        "kiro": "子任务正文 options",
        "agy": "Native Agy child only",
    }[source]
    page.reload(wait_until="domcontentloaded")
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    page.locator("#a-view-switch").click()
    page.locator(f'#session-view-menu [data-agent="{selected[0]}"]').click()
    expect(page.get_by_text(marker, exact=False).and_(page.locator("p:visible")).first).to_be_visible(
        timeout=15000
    )
    print(f"PASS {source} CLI history/watch --agent and Chromium selected the same child", flush=True)


def check_catalog_matrix(browser, binary, sources=SOURCES, *, child_history=False, pty_create=None):
    if pty_create is None and not child_history:
        check_catalog_matrix(browser, binary, sources, pty_create=False)
        check_catalog_matrix(browser, binary, sources, pty_create=True)
        return
    binary = Path(binary).resolve(strict=True)
    for source in sources:
        assert source in SOURCES, source
        with tempfile.TemporaryDirectory(prefix="sd-operator-catalog-") as directory, ExitStack() as stack:
            root = Path(directory)
            work = root / "source"
            work.mkdir()
            trash = work / "matrix-trash"
            trash.mkdir()
            env = {
                "SESSIONDOCK_TRASH_DIR": str(trash),
                "SESSIONDOCK_USAGE_PRICE_SYNC": "off",
                "SESSIONDOCK_RESOURCE_AGENT_MODE": "auto",
                "SESSIONDOCK_RESOURCE_AGENT_SOCKET": str(work / "catalog-collector.sock"),
            }
            pty_argv = None
            if pty_create:
                from session_cli_pty_create_fixtures import recorder
                from unittest.mock import patch
                import shlex

                pty_argv = recorder(work, source)
                if source == "codex":
                    # The Codex SDK fixture supplies the menu launcher's shell command.
                    stack.enter_context(
                        patch(
                            "terminal_browser.SHELL_SCRIPT", "exec " + shlex.join(pty_argv) + ' "$0" "$@"'
                        )
                    )
            node = (
                _picker_node(source, work, binary, env, pty_argv)
                if source in ("agy", "opencode")
                else provider(source, work, binary, cli="shared", extra_env=env, pty_argv=pty_argv)
            )
            local, peer, auth = stack.enter_context(node)
            owner = Path(auth["SESSIONDOCK_NODE_ID_FILE"]).read_text().strip()
            sid = getattr(peer, "sid", None)
            if source == "grok":
                with (peer.path / "chat_history.jsonl").open("ab") as file:
                    file.write(encoded({"type": "user", "content": "second Grok history event"}))
            if source == "opencode":
                peer.append(
                    next(iter(peer.sessions)),
                    {
                        "id": "msg_matrix",
                        "type": "user",
                        "text": "second history event",
                        "time": {"created": 2},
                    },
                )
            if source == "kiro":
                # ACP confirms identity. The observer reads native dataModelVersion=1 records.
                native = Path(peer.env["SESSIONDOCK_KIRO_ROOT"]) / "bucket" / sid
                native.mkdir(parents=True)
                (native / "session.json").write_text(
                    json.dumps(
                        {
                            "dataModelVersion": 1,
                            "id": sid,
                            "title": "Synthetic Kiro V3 Session",
                            "workspacePaths": [str(peer.work)],
                            "createdAt": "2026-10-18T00:00:00Z",
                            "lastModifiedAt": "2026-10-18T00:05:00Z",
                        }
                    )
                )
                (native / "messages.jsonl").write_bytes(
                    encoded(
                        {
                            "id": "u1",
                            "timestamp": "2026-10-18T00:03:00Z",
                            "payload": {"type": "user", "content": NEEDLES[source]},
                        }
                    )
                )
                with (native / "messages.jsonl").open("ab") as file:
                    file.write(
                        encoded(
                            {
                                "id": "a1",
                                "timestamp": "2026-10-18T00:04:00Z",
                                "payload": {"type": "assistant", "content": "second Kiro event"},
                            }
                        )
                    )
            if source == "codex":
                sid = CODEX_SID
                native = work / "codex/sessions" / f"rollout-2026-10-18T12-00-00-{sid}.jsonl"
                native.parent.mkdir(exist_ok=True)
                meta = {"id": sid, "cwd": str(work / "work"), "timestamp": "2026-10-18T12:00:00Z"}
                native.write_bytes(
                    b"".join(
                        encoded(row)
                        for row in (
                            codex_row("session_meta", meta),
                            codex_message("user", NEEDLES[source]),
                            codex_message("assistant", "catalog matrix answer", 2),
                        )
                    )
                )
            dest_corpus = corpus_at(root / "destination", 1)
            dest_auth = node_env(dest_corpus.root, free_port(), "127.0.0.0/8")
            stack.enter_context(
                isolated_server(
                    dest_corpus,
                    binary,
                    state_dir=dest_corpus.root / "state",
                    trash_dir=dest_corpus.root / "trash",
                    extra_env={
                        **dest_auth,
                        "SESSIONDOCK_PROC_ROOT": str(dest_corpus.root / "proc"),
                        "SESSIONDOCK_RESOURCE_AGENT_MODE": "off",
                    },
                )
            )
            dest = Path(dest_auth["SESSIONDOCK_NODE_ID_FILE"]).read_text().strip()

            def address(e, name, nid):
                return SimpleNamespace(
                    name=name, nid=nid, port=int(e["SESSIONDOCK_NODE_BIND"].rsplit(":", 1)[1]), token=TOKEN
                )

            hub_root = root / "hub"
            hub_root.mkdir()
            hub = Hub(
                binary.with_name("sessiondock-hub"),
                hub_root,
                [address(auth, "Catalog", owner), address(dest_auth, "Parent", dest)],
            )
            stack.callback(hub.stop)
            hub.start()
            base = f"http://127.0.0.1:{hub.port}"

            def cmd(*args, **options):
                result = _cmd(binary, base, local, root, *args, **options)
                record_case(source, args, rejected=options.get("error", False))
                return result

            nodes = cmd("nodes")["nodes"]
            assert {r["id"] for r in nodes} == {owner, dest}, nodes
            for label, nid in (("Catalog", owner), (dest, dest)):
                assert [r["id"] for r in cmd("nodes", "--node", label)["nodes"]] == [nid]
            rows = _until(
                lambda: cmd("list", "--node", owner, "--source", source, "--force")["sessions"],
                lambda rows: any(not sid or row["sid"] == sid for row in rows),
                "source inventory",
            )
            row = next(r for r in rows if not sid or r["sid"] == sid)
            uid, sid = row["uid"], row["sid"]
            modern = cmd("resolve", "--node", owner, "--source", source, "--sid", sid, legacy=False)["session"]
            assert modern["sid"] == f"{source}:{sid}" and "uid" not in modern, modern
            boot = work / "proc/sys/kernel/random/boot_id"
            boot.parent.mkdir(parents=True, exist_ok=True)
            boot.write_text("fixture-boot")
            binding = {
                "session": {"node_id": owner, "source": source, "sid": sid},
                "process": {"pid": 100, "start": 1000},
                "first_observed_at": time.time(),
                "launch_chain": [],
            }
            collector = Collector(work / "catalog-collector.sock", owner, [binding])
            stack.callback(collector.close)
            parent = cmd("resolve", "--source", "codex", "--sid", ROOT_SID, "--node", dest)["session"][
                "uid"
            ]
            context = browser.new_context(service_workers="block")
            stack.callback(context.close)
            context.add_init_script(
                f'localStorage.setItem("sessiondock.agentStartMode.{source}",JSON.stringify("cli"))'
            )
            page = context.new_page()
            page.route(
                "**/*",
                lambda route: (
                    route.continue_() if route.request.url.startswith(base + "/") else route.abort()
                ),
            )
            page.goto(base, wait_until="domcontentloaded")
            print(f"{source} catalog / models / history / resources", flush=True)
            if pty_create:
                from session_cli_pty_create_fixtures import check_create_cli

                page.locator(f'#side .item[data-uid="{uid}"]').click()
                expect(page.locator("#session-content-view")).to_contain_text(
                    NEEDLES[source], timeout=20000
                )
                check_create_cli(cmd, page, source, work, peer, owner, Path(row["cwd"]), uid)
                continue
            _read_catalog(cmd, page, source, uid, sid, owner, dest)
            if child_history:
                _check_child_history(cmd, page, source, peer, uid, owner)
                continue
            print(f"{source} metadata / cross-node relationships", flush=True)
            _metadata(cmd, page, uid, owner, parent)
            print(f"{source} interactive terminal / freeze / thaw / stop", flush=True)
            _run_controls(cmd, page, binary, base, local, root, source, uid, parent)
            print(f"{source} move / delete / trash", flush=True)
            _archive(cmd, source, work, uid, owner, dest)
            print("PASS catalog / lifecycle / archive matrix", source, flush=True)


if __name__ == "__main__":
    import argparse
    from playwright.sync_api import sync_playwright

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--sources", help="Comma-separated source names")
    parser.add_argument(
        "--child-history",
        action="store_true",
        help="Read an indexed native child via a private Hub and Chromium",
    )
    parser.add_argument(
        "--pty-create", action="store_true", help="Check PTY creation, native arguments and first input"
    )
    args = parser.parse_args()
    with sync_playwright() as pw:
        browser = pw.chromium.launch(
            headless=True, executable_path=os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE")
        )
        try:
            sources = (
                args.sources.split(",")
                if args.sources
                else (("claude", "codebuddy", "kiro", "agy") if args.child_history else SOURCES)
            )
            check_catalog_matrix(
                browser, args.binary, sources, child_history=args.child_history, pty_create=args.pty_create
            )
        finally:
            browser.close()
