"""Read the actual arguments and first PTY input of an isolated launcher process."""

# run_validation: skip

import json
import os
from pathlib import Path
import sys
import time


def recorder(work, source):
    return [sys.executable, __file__, "--observe", source, str(work)]


def _draw(source, draft, status=""):
    from cli_chat_fixtures import screen
    from fake_grok_composer import COMPOSER
    from fake_opencode_composer import composer

    if source in ("kiro", "droid", "codebuddy"):
        frame = screen(source, "draft" if draft else "ready", draft)
    elif source == "grok":
        frame = COMPOSER.replace("│ ❯ ", "│ ❯ " + draft) + "\x1b[2;7H"
    elif source == "opencode":
        rows, (row, column) = composer(draft, [])
        frame = "\n".join(rows) + f"\x1b[{row + 1};{column + 1}H"
    elif source == "codex":
        prompt = draft if draft else "\x1b[2mExplain this codebase\x1b[0m"
        frame = (
            (status or "Temporary Codex") + "\n\n› "
            + prompt
            + "\n\ngpt-6-luna low · /tmp\x1b[3;"
            + str(3 + len(draft))
            + "H"
        )
    else:
        rule = "─" * 48
        prompt = "❯ " if source == "claude" else "> "
        frame = (
            rule
            + "\n"
            + prompt
            + draft
            + "\n"
            + rule
            + "\n? for shortcuts     Fixture model · low\x1b[2;"
            + str(3 + len(draft))
            + "H"
        )
    os.write(1, ("\x1b[2J\x1b[H" + frame.replace("\n", "\r\n")).encode())


def _observe(source, work, argv):
    import tty

    tty.setraw(0)
    with (work / "created-argv.jsonl").open("a") as output:
        output.write(json.dumps({"args": argv, "cwd": os.getcwd(), "tty": os.isatty(0)}) + "\n")
    draft = ""
    status = ""
    if (work / "trust-screen").exists():
        question = (
            "Trust this workspace?\r\n❯ Trust, continue\r\n  Don't trust, exit" if source == "kiro"
            else "Do you trust the contents of this directory?\r\n  Yes, proceed       y\r\n  No, quit       n"
        )
        os.write(1, question.encode())
        with (work / "trust-input.bin").open("wb", buffering=0) as trace:
            while data := os.read(0, 8192):
                trace.write(data)
        return
    _draw(source, draft)
    with (work / "created-input.bin").open("ab", buffering=0) as received:
        while data := os.read(0, 8192):
            received.write(data)
            text = data.replace(b"\x1b[200~", b"").replace(b"\x1b[201~", b"").decode(errors="replace")
            if "\r" in text or "\n" in text:
                if source == "codex" and (draft + text).strip() == "/status":
                    status = "Session: 70000000-0000-4000-8000-000000000001"
                draft = ""
            else:
                draft += text
            _draw(source, draft, status)


def check_create_cli(cmd, page, source, work, peer, owner, cwd, existing_uid):
    models = {
        "claude": "claude-haiku-5-5",
        "grok": "grok-4.7",
        "codex": "gpt-6-luna",
        "kiro": "claude-haiku-5.5",
        "agy": "fixture-agy",
        "codebuddy": "fixture-buddy",
        "opencode": "fake/fake-model",
        "droid": "fixture-droid",
    }
    model = models[source]
    prompt = "Check first PTY input for " + source
    start = [
        "create",
        "cli",
        "--node",
        owner,
        "--source",
        source,
        "--cwd",
        cwd,
        "--no-parent",
        "--model",
        model,
        "--request-id",
        "catalog-first-prompt",
        "--prompt",
        prompt,
    ]
    if source == "opencode":
        error = cmd(*start, "--effort", "low", error=True)
        assert "effort" in error and not (work / "created-argv.jsonl").exists(), error
    else:
        start += ["--effort", "low"]
    created = cmd(*start)
    assert created["uid"] != existing_uid and created["instance_id"], created
    assert created["submission"] and created["submission"].get("ok", True), created
    argv_log = work / "created-argv.jsonl"
    first_input = work / "created-input.bin"
    deadline = time.monotonic() + 12
    while not (argv_log.exists() and first_input.exists() and prompt.encode() in first_input.read_bytes()):
        assert time.monotonic() < deadline, (
            source,
            created,
            argv_log.exists(),
            first_input.read_bytes() if first_input.exists() else None,
        )
        time.sleep(0.1)
    records = [json.loads(line) for line in argv_log.read_text().splitlines()]
    assert len(records) == 1 and records[0]["tty"] and records[0]["cwd"] == str(cwd), records
    argv = records[0]["args"]
    if source == "droid":
        overlay = json.loads(Path(argv[argv.index("--settings") + 1]).read_text())
        assert overlay["model"] == model and overlay["reasoningEffort"] == "low", overlay
    elif source == "kiro":
        sid = argv[argv.index("--resume-id") + 1]
        native = json.loads((peer.sessions / "bucket_v3" / sid / "session.json").read_text())
        launched = peer.received("session/new")[-1]["params"]
        assert native["modelId"] == model and native["effortLevel"] == "low", (native, launched)
        assert (
            launched["_meta"]["kiro"]["modelId"] == model
            and launched["_meta"]["kiro"]["effortLevel"] == "low"
        ), launched
    elif source == "opencode":
        sid = created["declared_sid"]
        api = json.loads((work / "opencode-created.json").read_text())
        payload = json.loads(api[api.index("--data") + 1])
        assert (
            payload["model"] == {"providerID": "fake", "id": "fake-model"} and payload["id"] == sid
        ), payload
        assert sid in argv, argv
    else:
        flag = "-m" if source in ("grok", "codex") else "--model"
        assert argv[argv.index(flag) + 1] == model, argv
        if source == "codex":
            assert any(
                a == "-c" and b == 'model_reasoning_effort="low"' for a, b in zip(argv, argv[1:])
            ), argv
        else:
            flag = "--reasoning-effort" if source == "grok" else "--effort"
            assert argv[argv.index(flag) + 1] == "low", argv
    replay = cmd(*start, legacy=False)
    address = replay.get("sid") or replay.get("launch_ref")
    assert isinstance(address, str) and address and "uid" not in replay, replay
    assert cmd("status", address, legacy=False)["running"], (source, address)
    assert (
        replay["record_id"] == created["record_id"] and replay["instance_id"] == created["instance_id"]
    ), replay
    received = first_input.read_bytes()
    _, pasted, after_prompt = received.partition(prompt.encode())
    assert pasted and (b"\r" in after_prompt or b"\n" in after_prompt), (source, received)
    assert received.count(prompt.encode()) == 1 and len(argv_log.read_text().splitlines()) == 1
    if replay.get("launch_ref"):
        from urllib.parse import parse_qs, urlsplit

        link = cmd("terminal", address, "--link", legacy=False)["url"]
        query = parse_qs(urlsplit(link).query)
        assert query.get("node") == [owner], link
        if query.get("sid") == ["tmux:" + replay["name"].split("~")[-1]]:
            selected = address
        else:
            selected = cmd("status", address)["native_uid"]
            assert cmd("resolve", query["sid"][0], "--node", owner)["session"]["uid"] == selected, link
        assert page.goto(link, wait_until="domcontentloaded").ok, link
        page.wait_for_function("uid => typeof S !== 'undefined' && S.sel === uid", arg=selected)
        instance = replay["instance_id"]
        refused = cmd("freeze", address, "--instance-id", "incorrect-instance", error=True)
        assert "不一致" in refused and cmd("status", address)["frozen"] is False, refused
        assert cmd("freeze", address, "--instance-id", instance)["frozen"] is True
        assert cmd("status", address)["frozen"] is True
        assert cmd("thaw", address)["frozen"] is False
        assert cmd("status", address)["frozen"] is False
        # This particular recorder consumes PTY input but writes no native turn.
        # Replaying the creation with --wait must retain the original receipt
        # and wait for native consumption without sending a second input.
        assert replay["submission"].get("await_native_echo"), replay
        error = cmd(*start, "--wait", "--timeout", "2", error=True, legacy=False)
        assert '"consumption":"unverified"' in error and '"state":"sent"' in error, error
        assert first_input.read_bytes().count(prompt.encode()) == 1
        assert cmd("stop", address, "--mode", "cli")["confirm_required"] is True
        stopped = cmd("stop", address, "--mode", "cli", "--confirm")
        assert stopped["stopped"] is True and stopped["instance_id"] == instance, stopped
        assert cmd("status", address)["running"] is False

    if source in ("grok", "kiro"):
        (work / "trust-screen").touch()
        guarded = list(start)
        guarded[guarded.index("catalog-first-prompt")] = "catalog-workspace-trust"
        failed = cmd(*guarded, error=True, legacy=False)
        assert "cli_workspace_trust" in failed and "terminal" in failed, failed
        assert (work / "trust-input.bin").read_bytes() == b""
    print(
        f"PASS {source} create cli sent its model settings and first prompt to the new PTY once", flush=True
    )


if __name__ == "__main__":
    assert sys.argv[1] == "--observe"
    _observe(sys.argv[2], Path(sys.argv[3]), sys.argv[4:])
