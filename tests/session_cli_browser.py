#!/usr/bin/env python3
"""Operate two private loopback nodes with the CLI and verify the delivered turns in Chromium."""
import argparse
from contextlib import ExitStack
import json
from itertools import product
import os
import pty
import select
import termios
import time
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright

from claude_sdk_fixtures import ClaudeFixture
from history_fixtures import BINARY, REPO, Corpus, isolated_server
from hub_fixtures import Hub, free_port, scoped
from node_auth_fixtures import TOKEN, node_env
from private_hosts import private_hosts
from session_cli_manage_fixtures import check_management
from session_cli_options_fixtures import COMMANDS, SOURCES, invalid_options, record_case
from send_browser import FAKE_CLI, claude_uid, initialize, wait_history


# A fake installed Codex. It only accepts exec with stdin, and models an
# older, incompatible version when the test creates the unsupported marker.
FAKE_EXEC = """import json, os, sys, uuid
from pathlib import Path
args = sys.argv[1:]
if args == ["--version"]:
    print("codex-cli synthetic")
    sys.exit(0)
assert args[0] == "exec" and args[-1] == "-", args
if "--model" in args:
    assert args[args.index("--model")+1] == "matrix-model"
    assert args[args.index("-c")+1] == 'model_reasoning_effort="low"'
mode = "ephemeral" if "--ephemeral" in args else "normal"
with Path("exec-invocations").open("a") as log:
    print(mode, file=log)
if mode == "ephemeral" and Path("unsupported").exists():
    sys.exit("unexpected argument '--ephemeral'")
prompt = sys.stdin.read()
assert prompt and all(prompt not in arg for arg in args)
reply = "reply " + prompt[::-1]
if mode == "normal":
    Path("provider-history.json").write_text(json.dumps([prompt, reply]))
if "--json" in args:
    assert mode == "normal"
    from history_fixtures import Corpus, codex_message, codex_row
    sid = str(uuid.uuid4())
    corpus = Corpus(Path(os.environ["SESSIONDOCK_CODEX_ROOT"]).parent)
    corpus.put(sid, "codex", [codex_row("session_meta", {"id":sid, "cwd":str(Path.cwd()),
        "timestamp":"2026-11-01T10:00:00Z"}), codex_message("user",prompt),
        codex_message("assistant",reply)], [])
    print(json.dumps({"type":"thread.started","thread_id":sid}))
    print(json.dumps({"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":reply}}))
    print(json.dumps({"type":"turn.completed","usage":{"input_tokens":3,"output_tokens":3}}))
else:
    print(reply)
"""


def cli(binary, base, home, local, *args, stdin=None, succeeds=True, parent=None, claude_sid=None, legacy=True):
    env = {"PATH": os.defpath, "HOME": str(home), "SESSIONDOCK_LOCAL_URL": local}
    if legacy:
        env["SESSIONDOCK_IDENTITY"] = "legacy"
    if parent:
        env["SESSIONDOCK_SESSION_UID"] = parent
    if claude_sid:
        env["CLAUDE_CODE_SESSION_ID"] = claude_sid
    result = subprocess.run([str(binary), "--hub", base, "--json", *map(str, args)],
                            env=env,
                            input=stdin or "", capture_output=True, text=True, timeout=60)
    if succeeds:
        assert result.returncode == 0, (args, result.stderr, result.stdout)
        return json.loads(result.stdout)
    assert result.returncode != 0, (args, result.stdout)
    return (result.stderr + result.stdout).strip()


def check_help(binary, hub_binary):
    # An invalid endpoint makes accidental service discovery fail immediately.
    env = {"PATH": os.defpath, "SESSIONDOCK_URL": "invalid-url"}

    def read(*args, entry=binary):
        return subprocess.run([str(entry), *args], env=env, capture_output=True,
                              text=True, timeout=10, check=True).stdout

    commands = """nodes models list search resolve create resume continue send steer status history watch
                  wait queue requests respond interrupt stop freeze thaw terminal fork compact rewind
                  tree parent rename group star unstar usage resources move delete trash""".split()
    overview = read("help")
    for command in commands:
        assert command in overview.split(), command
        page = read(command, "--help")
        assert page.startswith(f"用法  sessiondock {command}"), (command, page)
        assert all(field in page for field in ("适用模式", "公共选项", "--node", "示例")), command
        assert page == read("help", command), command
        assert page == read("operator", command, "--help", entry=hub_binary), command
        help_options = page.partition("命令参数")[2].partition("公共选项")[0]
        for flag in COMMANDS[command].split():
            assert "--" + flag in help_options, (command, flag)

    exec_help = read("create", "exec", "-h")
    assert exec_help == read("help", "create", "exec") == read("create", "--mode=exec", "--help")
    assert exec_help == read("operator", "create", "exec", "--help", entry=hub_binary)
    assert all(term in exec_help for term in ("--ephemeral", "--detach", "--prompt-file",
                                              "--no-parent", "job_ref", "恢复会话", "文档改写"))

    def options(page):
        return "\n".join(line.split("  ", 1)[0] for line in (row.strip() for row in page.partition("命令参数")[2].partition("公共选项")[0].splitlines()))

    assert "--create-cwd" not in options(exec_help) and "--wait" not in options(exec_help)
    for mode in ("cli", "sdk"):
        flags = options(read("create", mode, "--help"))
        assert "--ephemeral" not in flags and "--detach" not in flags
        assert "--create-cwd" in flags and "--wait" in flags
    for args in (("create",), ("create", "sdk")):
        page = read(*args, "--help")
        assert all(term in page for term in ("Unified 2.0.13", "session.sqlite", "create sdk --source grok", "恢复后继续收发均可用"))
    assert "仅 SDK" in read("steer", "-h") and "交互式 CLI" in read("send", "-h")
    models_help = read("models", "-h")
    assert "--refresh" in models_help and "omp" in models_help, models_help
    assert "omp" in read("queue", "-h") and "fork --before" in read("rewind", "-h")
    assert "--members" in options(read("trash", "purge", "-h"))
    assert "--confirm" not in options(read("trash", "restore", "-h"))
    assert read("help", "queue", "retry") == read("queue", "UID", "retry", "ITEM", "-h")
    pipe_in, pipe_out = os.pipe()
    os.close(pipe_in)
    with os.fdopen(pipe_out, "wb") as closed_pipe:
        subprocess.run([str(binary), "create", "--help"], stdout=closed_pipe,
                       stderr=subprocess.PIPE, env=env, timeout=10, check=True)
    assert subprocess.run([str(binary), "help", "create", "typo"], env=env,
                          capture_output=True, timeout=10).returncode != 0


def start_nodes(stack, root, binary, host):
    sdk = ClaudeFixture(root / "sdk-node")
    sdk_node = SimpleNamespace(name="SdkNode", token=TOKEN, port=free_port())
    sdk_env = node_env(sdk.root, sdk_node.port, "127.0.0.0/8")
    sdk_env["SESSIONDOCK_USAGE_PRICE_SYNC"] = "off"
    sdk_node.local = stack.enter_context(sdk.server(binary, sdk_env))
    sdk_node.nid = Path(sdk_env["SESSIONDOCK_NODE_ID_FILE"]).read_text().strip()

    terminal = root / "terminal-node"
    for name in ("workspace", "host", "ledger", "state", "home", "claude", "codex", "grok", "audit", "trash"):
        (terminal / name).mkdir(mode=0o700, parents=True)
    fake = terminal / "fake-exec.py"
    fake.write_text(f"import sys\nsys.path.insert(0, {str(REPO / 'tests')!r})\n" + FAKE_EXEC)
    fake_claude = terminal / "fake-claude.py"
    fake_claude.write_text(f"""import os, sys
if "--print" in sys.argv:
    import json, uuid
    args = sys.argv[1:]
    form = args[args.index("--output-format")+1]
    expected = ["--print", "--output-format", form]
    if "--no-session-persistence" in args:
        expected.append("--no-session-persistence")
    if "--model" in args:
        expected.extend(["--model","matrix-model","--effort","low"])
    assert args == expected, args
    output = "Claude " + sys.stdin.read()[::-1]
    print(json.dumps(dict(session_id=str(uuid.uuid4()),result=output)) if form == "json" else output)
else:
    os.execv(sys.executable, [sys.executable, {str(FAKE_CLI)!r}, "--reply", *sys.argv[1:]])
""")
    config = terminal / "launcher.json"
    config.touch(mode=0o600)
    config.write_text(json.dumps({
        "schema": 2, "host_binary": str(host), "host_dir": str(terminal / "host"),
        "adapters": [{"id": "fixed-grok", "source": "grok", "executable": "/bin/true", "args": []}],
        "profiles": [
            {"id": "synthetic-claude", "source": "claude", "executable": sys.executable,
             "args": [str(fake_claude)], "new_args": ["--session-id", "{session_id}"],
             "resume_args": ["--resume", "{sid}"],
             "env": {"HOME": str(terminal / "home"), "TERM": "xterm-256color",
                     "SESSIONDOCK_TEST_CLAUDE_ROOT": str(terminal / "claude")}},
            {"id": "synthetic-codex", "source": "codex", "executable": sys.executable,
             "args": [str(fake)], "env": {"HOME": str(terminal / "home")}},
        ]}))
    initialize("--initialize-lifecycle", terminal / "ledger", binary)
    cli_node = SimpleNamespace(name="CliNode", token="terminal-test-" * 4, port=free_port())
    (terminal / "node-token").touch(mode=0o600)
    (terminal / "node-token").write_text(cli_node.token + "\n")
    cli_env = node_env(terminal, cli_node.port, "127.0.0.0/8")
    stack.enter_context(private_hosts(terminal))
    stack.enter_context(isolated_server(Corpus(terminal), binary, host_dir=terminal / "host",
                                        lifecycle_dir=terminal / "ledger", launcher_config=config,
                                        state_dir=terminal / "state", audit_dir=terminal / "audit", trash_dir=terminal / "trash",
                                        log_path=terminal / "service.log", extra_env=cli_env))
    cli_node.nid = Path(cli_env["SESSIONDOCK_NODE_ID_FILE"]).read_text().strip()
    return sdk, terminal, sdk_node, cli_node


def exercise_sessions(page, cmd, root, sdk, terminal, sdk_node, cli_node):
    for source in ("shell", "unknown-source"):
        for mode in ("cli", "sdk"):
            reason = cmd("models", "--node", cli_node.nid, "--source", source, "--mode", mode, succeeds=False)
            assert source in reason, reason
    sdk_models = cmd("models", "--node", sdk_node.nid, "--source", "claude", "--mode", "sdk", "--refresh")
    assert "models" in sdk_models or "models" in (sdk_models.get("raw") or {}), sdk_models
    cli_models = cmd("models", "--node", cli_node.nid, "--source", "claude", "--mode", "cli", "--refresh")
    assert "models" in cli_models or "models" in (cli_models.get("raw") or {}), cli_models
    # H17/M17: OMP management & model_syntax validation through live Hub resolution.
    omp_uid = scoped(cli_node.nid, "omp:synthetic-omp-check")
    omp_rewind_err = cmd("rewind", omp_uid, "--before", "entry-1", succeeds=False)
    assert "fork --before" in omp_rewind_err, omp_rewind_err
    omp_create_err = cmd("create", "sdk", "--node", cli_node.nid, "--source", "omp",
                         "--cwd", terminal / "workspace", "--model", "bare-model", succeeds=False)
    assert "provider/model" in omp_create_err, omp_create_err
    omp_send_err = cmd("send", omp_uid, "--mode", "sdk", "--model", "bare-model", "-p", "hi", succeeds=False)
    assert "provider/model" in omp_send_err, omp_send_err
    omp_steer_err = cmd("queue", omp_uid, "steer", "bridge:1", succeeds=False)
    assert "不支持把 bridge:" not in omp_steer_err, omp_steer_err
    print("PASS live Hub models --refresh + OMP queue steer bridge:/rewind/provider-model validation", flush=True)
    for flag in ("--model", "--effort"):
        missing = terminal / ("fixed-profile-" + flag[2:])
        error = cmd("create", "cli", "--node", cli_node.name, "--source", "grok",
                    flag, "low", "--create-cwd", "--cwd", missing, succeeds=False)
        assert "launch_model" in error and not missing.exists(), (missing, error)
    nodes = cmd("nodes")["nodes"]
    assert {node["id"] for node in nodes} == {sdk_node.nid, cli_node.nid}, nodes

    empty = cmd("create", "--node", sdk_node.nid, "--source", "claude",
                "--cwd", sdk.cwd, "--request-id", "sdk-empty")
    assert empty["uid"].startswith("claude:" + sdk_node.nid + "~") and not sdk.frames("user")
    cmd("create", "--node", sdk_node.nid, "--source", "claude", "--cwd", sdk.cwd,
        "--ephemeral", "-p", "invalid SDK mode", succeeds=False)

    first = "SDK first turn from remote CLI"
    sdk_args = ["create", "--node", sdk_node.name, "--source", "claude", "--cwd", sdk.cwd,
                "-p", first, "--request-id", "sdk-first"]
    uid = cmd(*sdk_args)["uid"]
    assert uid.startswith("claude:" + sdk_node.nid + "~") and uid != empty["uid"], uid
    assert cmd(*sdk_args)["uid"] == uid
    page.reload(wait_until="domcontentloaded")
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    expect(page.locator("#session-content-view")).to_contain_text("Claude synthetic final " + first,
                                                                   timeout=30000)

    snapshot = cmd("watch", uid, "--mode", "sdk", "--once", "--timeout", "8")
    assert snapshot["type"] == "snapshot", snapshot
    prompt_file = root / "dispatch.txt"
    prompt_file.write_text("第二条任务\nkeep both lines", encoding="utf-8")
    cmd("send", uid, "--prompt-file", prompt_file, "--request-id", "sdk-second")
    expect(page.locator("#session-content-view")).to_contain_text("Claude synthetic final 第二条任务",
                                                                   timeout=30000)
    frames = [frame["message"]["content"] for frame in sdk.frames("user")]
    assert frames.count(first) == 1 and frames.count(prompt_file.read_text()) == 1, frames
    count = len(frames)
    cmd("send", uid, "-p", "conflicting text", "--prompt-file", prompt_file, succeeds=False)
    assert len(sdk.frames("user")) == count

    replay = cmd("send", uid, "--prompt-file", prompt_file, "--request-id", "sdk-second")
    assert replay["accepted"] and len(sdk.frames("user")) == count, replay
    conflict = cmd("send", uid, "-p", "different body", "--request-id", "sdk-second", succeeds=False)
    assert "request_conflict" in conflict and len(sdk.frames("user")) == count, conflict
    failed = cmd("send", uid, "-p", "error", "--request-id", "sdk-error", "--wait", "--timeout", "10", succeeds=False)
    assert '"task_status":"failed"' in failed and "synthetic native execution failure" in failed, failed

    # Wait tracks the provider while the synthetic peer is holding the turn.
    cmd("send", uid, "hold", "--request-id", "sdk-held")
    delivery = cmd("wait", uid, "--mode", "sdk", "--request-id", "sdk-held", "--timeout", "2", succeeds=False)
    assert "等待超时" in delivery, delivery
    expect(page.locator(".sdk-live")).to_contain_text("streaming Claude progress", timeout=10000)
    page.locator("#sdk-stop").click()
    expect(page.locator(".sdk-live")).to_contain_text("Claude interrupted")

    text = "PTY first prompt from stdin"
    create = ["create", "--mode", "cli", "--node", cli_node.name, "--source", "claude",
              "--cwd", terminal / "workspace", "--prompt-file", "-", "--request-id", "pty-first"]
    receipt = cmd(*create, stdin=text)
    assert cmd(*create, stdin=text)["record_id"] == receipt["record_id"]
    local_uid = claude_uid(terminal, receipt["declared_sid"])
    pty_uid = scoped(cli_node.nid, local_uid)
    page.reload(wait_until="domcontentloaded")
    page.locator(f'#side .item[data-uid="{pty_uid}"]').click()
    wait_history(page, "OK: " + text)
    native = terminal / "claude/project-history" / (receipt["declared_sid"] + ".jsonl")
    entries = [json.loads(line) for line in native.read_text().splitlines()]
    assert sum(row.get("message", {}).get("content") == text for row in entries) == 1
    assert text not in str(sdk.frames("user"))
    cmd("status", pty_uid)
    cmd("star", pty_uid)
    assert cmd("delete", pty_uid)["preview"] is True
    recent = cmd("list", "--node", cli_node.name, "--agent", "claude", "--since", "7d")["sessions"]
    assert any(row["uid"] == pty_uid for row in recent), recent
    assert all(row["node_id"] == cli_node.nid for row in recent)
    cmd("status", pty_uid, "--node", sdk_node.name, succeeds=False)
    page.reload(wait_until="domcontentloaded")
    page.locator(f'#side .item[data-uid="{pty_uid}"]').click()
    wait_history(page, "OK: " + text)
    expect(page.locator("#a-star")).to_have_attribute("aria-pressed", "true")
    return uid, pty_uid


def wait_for_child(cmd, parent, child):
    deadline = time.monotonic() + 20
    while True:
        tree = cmd("tree", parent)["sessions"]
        if any(row["uid"] == child and row["parent_uid"] == parent for row in tree):
            return tree
        assert time.monotonic() < deadline, (parent, child, tree, cmd("parent", child))
        time.sleep(.2)


def open_nested_child(page, parent_uid, child_uid):
    page.reload(wait_until="domcontentloaded")
    page.wait_for_function("T.listLoaded")
    if not page.evaluate("S.nest"):
        page.locator("#nest-toggle").click()
    row = page.locator(f'#side .item[data-uid="{child_uid}"]')
    caret = page.locator(f'#side .item[data-uid="{parent_uid}"] .nest-caret')
    expect(caret).to_be_visible()
    if caret.get_attribute("aria-expanded") == "false":
        caret.click()
    expect(row).to_have_attribute("data-depth", "1")
    row.click()


def exercise_explicit_sdk_parent(page, cmd, binary, sdk, sdk_node, cli_node, parent_uid):
    parent = cmd("resolve", parent_uid)["session"]["sid"]
    prompt = "SDK child with explicit parent"
    args = ("create", "sdk", "--node", sdk_node.nid, "--source", "claude", "--cwd", sdk.cwd,
            "--parent", f"{cli_node.name}/{parent}", "--request-id", "explicit-remote-parent", "-p", prompt)
    error = cli(binary, sdk_node.local, sdk.home, sdk_node.local, *args, succeeds=False)
    assert "连接 Hub" in error and "SESSIONDOCK_URL" in error, error
    child = cmd(*args)["uid"]
    wait_for_child(cmd, parent_uid, child)
    open_nested_child(page, parent_uid, child)
    expect(page.locator("#session-content-view")).to_contain_text("Claude synthetic final " + prompt)
    print("PASS explicit SDK parent: local endpoint reports Hub requirement, Hub resolves named parent and nests child", flush=True)


def exercise_parent(page, cmd, parent, terminal, target):
    args = ["create", "cli", "--node", target.name, "--source", "claude", "--cwd", terminal / "workspace"]
    child = cmd(*args, "-p", "child session", "--request-id", "auto-child", parent=parent)
    independent = cmd(*args, "--no-parent", "-p", "independent session",
                      "--request-id", "independent-child", parent=parent)
    cmd(*args, "--parent", parent, "--no-parent", "-p", "conflicting parent", succeeds=False)
    child_uid = scoped(target.nid, claude_uid(terminal, child["declared_sid"]))
    independent_uid = scoped(target.nid, claude_uid(terminal, independent["declared_sid"]))
    tree = wait_for_child(cmd, parent, child_uid)
    assert all(row["uid"] != independent_uid for row in tree)
    assert not cmd("parent", independent_uid)["nest_parent"]

    open_nested_child(page, parent, child_uid)
    wait_history(page, "OK: child session")

    parent_sid = cmd("parent", child_uid)["nest_parent"]["sid"]
    cmd("parent", child_uid, "--clear")
    retried = cmd(*args, "-p", "child session", "--request-id", "auto-child", parent=parent)
    assert retried["record_id"] == child["record_id"]
    assert all(row["uid"] != child_uid for row in cmd("tree", parent)["sessions"])
    assert not cmd("parent", child_uid)["nest_parent"]
    native_context = cmd(*args, "-p", "child via native session ID",
                         "--request-id", "native-environment", claude_sid=parent_sid)
    via_env = scoped(target.nid, claude_uid(terminal, native_context["declared_sid"]))
    wait_for_child(cmd, parent, via_env)


def exercise_exec_parent(cmd, parent, terminal, target):
    args = ["create", "exec", "--node", target.name, "--source", "codex", "--cwd", terminal / "workspace"]
    # Private jobs can retain a parent reference without creating a native session.
    (terminal / "workspace/unsupported").unlink()
    ephemeral = cmd(*args, "--ephemeral", "-p", "private linked task", parent=parent)
    assert ephemeral["nest_parent"]["source"] == "claude" and not ephemeral.get("native_sid"), ephemeral
    normal = cmd(*args, "-p", "linked task", "--request-id", "exec-with-parent", parent=parent)
    assert normal["native_sid"] and normal["nest_parent"] == ephemeral["nest_parent"], normal
    assert normal["output"].strip() == "reply " + "linked task"[::-1], normal
    child = cmd("resolve", "--node", target.name, "--sid", normal["native_sid"], "--source", "codex")["session"]["uid"]
    wait_for_child(cmd, parent, child)
    other = cmd(*args, "--no-parent", "-p", "standalone task", parent=parent)
    assert other["native_sid"] and not other.get("nest_parent"), other
    standalone = cmd("resolve", "--node", target.name, "--sid", other["native_sid"], "--source", "codex")["session"]["uid"]
    assert not cmd("parent", standalone)["nest_parent"]
    assert all(row["uid"] != standalone for row in cmd("tree", parent)["sessions"])


def exercise_terminal(page, binary, base, root, uid, local):
    master, slave = pty.openpty()
    settings = termios.tcgetattr(slave)
    with ExitStack() as stack:
        stack.callback(os.close, slave)
        stack.callback(os.close, master)
        proc = subprocess.Popen([str(binary), "--hub", base, "terminal", uid],
                                stdin=slave, stdout=slave, stderr=slave,
                                env={"HOME": str(root), "PATH": os.defpath, "TERM": "xterm-256color",
                                     "SESSIONDOCK_LOCAL_URL": local})
        def cleanup():
            if proc.poll() is None:
                proc.kill()
            proc.wait()
        stack.callback(cleanup)

        received = bytearray()
        def await_text(marker):
            deadline = time.monotonic() + 15
            while marker not in received:
                remaining = deadline - time.monotonic()
                assert remaining > 0 and proc.poll() is None, (marker, bytes(received[-800:]), proc.poll())
                if select.select([master], [], [], min(remaining, .3))[0]:
                    received.extend(os.read(master, 8192))

        await_text("已连接终端".encode())
        await_text(b"FAKE_CLAUDE_READY")
        text = "PTY remote keyboard input"
        os.write(master, text.encode() + b"\r")
        await_text(b"> " + text.encode())
        os.write(master, b"\x1d")
        assert proc.wait(timeout=10) == 0
        assert termios.tcgetattr(slave) == settings
    wait_history(page, "OK: " + text)


def exercise_exec(cmd, root, terminal, node):
    cwd = terminal / "workspace"
    base = ["create", "--node", node.name, "--mode", "exec", "--source", "codex", "--cwd", cwd]
    normal = "normal exec prompt"
    receipt = cmd(*base, "-p", normal, "--detach", "--request-id", "exec-normal")
    duplicate = cmd(*base, "-p", normal, "--detach", "--request-id", "exec-normal")
    assert duplicate["job_id"] == receipt["job_id"]
    result = cmd("wait", "--node", node.name, "--job-id", receipt["job_id"])
    assert result["status"] == "succeeded" and result["exit_code"] == 0, result
    assert json.loads((cwd / "provider-history.json").read_text()) == [normal, "reply " + normal[::-1]]

    private = "temporary exec input"
    reply = "reply " + private[::-1]
    ephemeral = cmd(*base, "--ephemeral", "--prompt-file", "-", "--request-id", "exec-private", stdin=private)
    assert ephemeral["status"] == "succeeded" and ephemeral["output"].rstrip("\n") == reply, ephemeral
    assert cmd("status", "--node", node.name, "--job-id", ephemeral["job_id"])["status"] == "succeeded"
    cmd("wait", "--node", node.name, "--job-id", ephemeral["job_id"], succeeds=False)
    cmd(*base, "--ephemeral", "--prompt-file", "-", "--request-id", "exec-private", stdin=private, succeeds=False)
    cmd(*base, "--ephemeral", succeeds=False)

    claude = cmd("create", "exec", "--node", node.name, "--source", "claude", "--cwd", cwd,
                 "--ephemeral", "--request-id", "exec-claude-private", "-p", private)
    assert claude["output"].rstrip("\n") == "Claude " + private[::-1], claude

    # Unsupported provider versions must fail with zero normal-history fallback invocations.
    (cwd / "unsupported").touch()
    cmd(*base, "--ephemeral", "-p", private, "--request-id", "exec-incompatible", succeeds=False)
    assert (cwd / "exec-invocations").read_text().splitlines() == ["normal", "ephemeral", "ephemeral"]
    assert json.loads((cwd / "provider-history.json").read_text())[0] == normal
    for path in root.rglob("*"):
        if path.is_file():
            data = path.read_bytes()
            assert private.encode() not in data and private[::-1].encode() not in data, path.relative_to(root)


def exercise_exec_matrix(cmd, root, terminal, node, parent):
    workspace = terminal / "workspace" / "exec-matrix"
    workspace.mkdir()
    prompt_file = root / "matrix-prompt"
    text = "--exact multi-line\nvalue"
    prompt_file.write_text(text)
    forms = {
        "inline": (["--prompt=" + text], None),
        "file": (["--prompt-file", prompt_file], None),
        "stdin": (["--prompt-file", "-"], text),
    }
    for source, ephemeral, detach, form in product(SOURCES, (False, True), (False, True), forms):
        request = f"exec-{source}-{ephemeral}-{detach}-{form}"
        prompt, stdin = forms[form]
        argv = ["create", "exec", "--node", node.name, "--source", source, "--cwd", workspace,
                "--model", "matrix-model", "--effort", "low", "--request-id", request, *prompt]
        if ephemeral:
            argv.append("--ephemeral")
        argv += ["--detach"] if detach else ["--timeout", "12"]
        argv += ["--parent", parent] if form == "file" else ["--no-parent"]
        if source not in ("codex", "claude"):
            reason = cmd(*argv, stdin=stdin, succeeds=False)
            assert "exec_unsupported" in reason, (source, reason)
            continue

        result = cmd(*argv, stdin=stdin)
        if detach:
            job = result["job_ref"]
            selector = ["--job-id", job] if form == "file" else ["exec", job]
            status = cmd("status", *selector)
            assert status["job_id"] == result["job_id"] and status["ephemeral"] == ephemeral, status
            result = cmd("wait", *selector, "--timeout", "12")
        assert result["ephemeral"] == ephemeral and result["exit_code"] == 0
        prefix = "reply " if source == "codex" else "Claude "
        assert result["output"].strip() == prefix + text[::-1]
        assert bool(result.get("nest_parent")) == (form == "file")
        if ephemeral:
            error = cmd("wait", "--job-id", result["job_ref"], succeeds=False)
            assert "exec_output_expired" in error, error

        # The original ID remains bound to its source and persistence mode after consumption.
        other_source = "claude" if source == "codex" else "codex"
        original = ["create", "exec", "--node", node.name, "--cwd", workspace, "-p", "other",
                    "--request-id", request, "--no-parent", "--detach"]
        for attempted_source, attempted_ephemeral in ((other_source, ephemeral), (source, not ephemeral)):
            flags = ["--ephemeral"] if attempted_ephemeral else []
            error = cmd(*original, "--source", attempted_source, *flags, succeeds=False)
            assert "exec_request_conflict" in error, error
    print("PASS exec source × persistence × foreground/background × prompt transport (96 combinations)", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--host-binary", type=Path)
    parser.add_argument("--hub-binary", type=Path)
    parser.add_argument("--options-report", type=Path, help="save the per-invocation invalid-option matrix as CSV")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    host_binary = args.host_binary
    if host_binary is None:
        host_binary = next(
            (candidate for candidate in (binary.with_name("ptyhost"), REPO / "target/release/ptyhost", REPO / "target/debug/ptyhost") if candidate.is_file()),
            REPO / "target/debug/ptyhost",
        )
    hub_binary = (args.hub_binary or binary.with_name("sessiondock-hub")).resolve(strict=True)
    check_help(binary, hub_binary)
    invalid_options(binary, args.options_report)
    with tempfile.TemporaryDirectory(prefix="sd-session-cli-") as temporary, ExitStack() as stack:
        root = Path(temporary)
        sdk, terminal, sdk_node, cli_node = start_nodes(stack, root, binary, host_binary.resolve(strict=True))
        hub_root = root / "hub"
        hub_root.mkdir()
        hub = Hub(hub_binary, hub_root, [sdk_node, cli_node])
        stack.callback(hub.stop)
        hub.start()
        base = f"http://127.0.0.1:{hub.port}"
        job_sources = {}
        def cmd(*args, **kwargs):
            value = cli(binary, base, root, sdk_node.local, *args, **kwargs)
            words = list(map(str, args))
            if "--source" in words:
                source = words[words.index("--source") + 1]
            else:
                source = next((word.partition(":")[0] for word in words if word.partition(":")[0] in SOURCES), "node")
                source = next((job_sources[word] for word in words if word in job_sources), source)
            if args[0] == "create" and isinstance(value, dict) and value.get("job_id"):
                job_sources[value["job_id"]] = job_sources[value["job_ref"]] = source
            record_case(source, args, rejected=not kwargs.get("succeeds", True))
            return value
        with sync_playwright() as pw:
            browser = pw.chromium.launch(headless=True, executable_path=os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"))
            try:
                page = browser.new_page(service_workers="block")
                page.route("**/*", lambda route: route.continue_()
                           if route.request.url.startswith(base + "/") else route.abort())
                page.goto(base, wait_until="domcontentloaded")
                sdk_uid, pty_uid = exercise_sessions(page, cmd, root, sdk, terminal, sdk_node, cli_node)
                for old_uid in (sdk_uid, pty_uid):
                    row = cmd("resolve", old_uid, legacy=False)["session"]
                    assert "uid" not in row and old_uid not in json.dumps(row), row
                    address = scoped(row["node"], row["sid"])
                    info = cmd("status", address, legacy=False)
                    assert old_uid not in json.dumps(info), info
                    assert cmd("resolve", address, legacy=False)["session"]["sid"] == row["sid"]
                    rows = cmd("list", "--node", row["node"], "--active", legacy=False)["sessions"]
                    assert any(r["sid"] == row["sid"].partition(":")[2] for r in rows), rows
                exercise_terminal(page, binary, base, root, pty_uid, sdk_node.local)
                exercise_exec(cmd, root, terminal, cli_node)
                exercise_explicit_sdk_parent(page, cmd, binary, sdk, sdk_node, cli_node, pty_uid)
                exercise_parent(page, cmd, sdk_uid, terminal, cli_node)
                exercise_exec_parent(cmd, sdk_uid, terminal, cli_node)
                exercise_exec_matrix(cmd, root, terminal, cli_node, sdk_uid)
                check_management(page, cmd, sdk_uid, pty_uid, sdk_node, cli_node)
                from session_cli_catalog_matrix_fixtures import check_catalog_matrix
                check_catalog_matrix(browser, binary)
            finally:
                browser.close()
    print("PASS offline command help and cross-machine session CLI: SDK, PTY, ordinary and ephemeral exec, prompts and idempotency")


if __name__ == "__main__":
    main()
