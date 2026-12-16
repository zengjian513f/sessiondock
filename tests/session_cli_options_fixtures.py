"""Exercise the operator executable's option grammar for all eight agent sources."""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import subprocess

SOURCES = "codex claude grok opencode agy kiro droid codebuddy".split()
# Independent grammar oracle. Commands with multiple forms use their union here;
# the form-specific calls below exercise valid options in the wrong context.
CREATE = "mode source cwd prompt prompt-file parent no-parent model effort request-id wait timeout create-cwd"
COMMANDS = {
    "nodes": "", "models": "mode source cwd refresh", "list": "source project active since force",
    "search": "source limit regex case word", "resolve": "source sid record exact", "create": CREATE + " ephemeral detach",
    "continue": CREATE, "resume": "mode prompt prompt-file request-id wait timeout",
    "send": "mode prompt prompt-file model effort request-id wait timeout agent",
    "steer": "mode prompt prompt-file request-id turn-id wait timeout agent",
    "status": "job-id request-id mode agent", "history": "agent cursor limit start record exact",
    "watch": "agent once timeout mode", "wait": "job-id mode agent request-id turn-id timeout",
    "queue": "confirm request-id", "requests": "", "respond": "result",
    "interrupt": "", "stop": "tree mode confirm", "freeze": "instance-id",
    "thaw": "instance-id", "terminal": "link force", "tree": "", "parent": "clear",
    "group": "clear", "star": "", "unstar": "", "usage": "", "resources": "scope",
    "rename": "request-id", "compact": "request-id", "fork": "before request-id",
    "rewind": "before last-seen confirm request-id", "move": "to members confirm operation-id status cancel plan",
    "delete": "tree confirm members request-id status record", "trash": "confirm members",
}
FLAGS = set("ephemeral detach create-cwd no-parent wait once plan active link force confirm tree clear status cancel regex case word exact refresh".split())
SOURCE_ALIAS = set("models list search resolve create continue".split())


def invalid_options(binary, report=None):
    env = {"PATH": os.defpath, "SESSIONDOCK_URL": "invalid-service", "TOKIO_WORKER_THREADS": "1"}
    keys = sorted(set().union(*(opts.split() for opts in COMMANDS.values())))
    def cases():
        for source in SOURCES:
            uid = source + ":option-check"
            for cmd, supported in COMMANDS.items():
                pos = [cmd, uid]
                if cmd in SOURCE_ALIAS:
                    pos = [cmd, "--source", source]
                # A node list and trash listing have no user/provider operand.
                if cmd in ("nodes", "trash"):
                    pos = [cmd]
                for key in keys:
                    canon = "source" if key == "agent" and cmd in SOURCE_ALIAS else key
                    if canon not in supported.split():
                        yield source, [*pos, "--"+key, *([] if key in FLAGS else ["sample"])], "--"+canon
            for extra, expected in [
                (["models","--source",source,"--mode","cli","--cwd","/example"], "--cwd"),
                (["create","sdk","--source",source,"--timeout","1"], "--timeout"),
                (["create","exec","--source",source,"--detach","--timeout","1"], "--timeout"),
                (["resume",uid,"--timeout","1"], "--timeout"), (["send",uid,"--timeout","1"], "--timeout"),
                (["status",uid,"--mode","cli"], "--mode"), (["status",uid,"--agent","child"], "--agent"),
                (["status","--job-id","JOB","--request","receipt"], "--request-id"),
                (["wait","exec","JOB","--turn","turn"], "--turn-id"),
                (["terminal",uid,"--force","--link"], "--force"), (["terminal",uid,"--force","--json"], "--force"),
                (["queue",uid,"--apply"], "--confirm"), (["queue",uid,"--request","receipt"], "--request-id"),
                (["queue",uid,"steer","item","--confirm"], "--confirm"),
                (["trash","list","--confirm"], "--confirm"), (["trash","restore","entry","--apply"], "--confirm"),
                (["create","exec","--source",source,"--model","--ephemeral","-p","test"], "--model"),
                (["create","exec","--source",source,"--prompt","--ephemeral"], "--prompt"),
                (["send",uid,"--model=","-p","test"], "--model"),
                (["queue", uid, "steer", "item", "--request", "receipt"], "--request-id"),
                (["search","term","--source",source,"--limit","many"], "--limit"),
                (["history",uid,"--start","bad"], "--start"),
                (["history",uid,"--limit","0"], "--limit"),
            ]:
                yield source, extra, expected

    def rejected(case):
        source, argv, expected = case
        p = subprocess.run([str(binary), *argv], capture_output=True, text=True, env=env, timeout=15)
        assert p.returncode and expected in p.stderr and 'invalid-service' not in p.stderr, (source, argv, p.stderr)
        return (source, argv[0], " ".join(argv[1:]), "rejected", expected)
    with ThreadPoolExecutor(max_workers=6) as pool:
        rows = list(pool.map(rejected, cases()))
    check_omp_and_refresh_options(binary)
    if report is not None:
        import csv
        with Path(report).open("w", newline="") as f:
            writer = csv.writer(f)
            writer.writerow(("source", "command", "arguments", "result", "diagnostic"))
            writer.writerows(rows)
    print(f"PASS {len(rows)} invalid command/option contexts, {len(SOURCES)} sources, {len(COMMANDS)} commands", flush=True)


def check_omp_and_refresh_options(binary):
    """M17: Offline OMP --cwd rejection and models --refresh grammar checks."""
    env = {"PATH": os.defpath, "SESSIONDOCK_URL": "invalid-service", "TOKIO_WORKER_THREADS": "1"}
    # Offline syntax rejection must happen before Client::new parses SESSIONDOCK_URL.
    p = subprocess.run(
        [str(binary), "models", "--source", "omp", "--cwd", "/example"],
        capture_output=True,
        text=True,
        env=env,
        timeout=15,
    )
    assert p.returncode and "--cwd" in p.stderr and "RelativeUrlWithoutBase" not in p.stderr, p.stderr
    # Valid --refresh forms must pass args.check() and reach Client::new (RelativeUrlWithoutBase).
    for argv in (
        ["models", "--source", "claude", "--refresh"],
        ["models", "--source", "omp", "--mode", "cli", "--refresh"],
    ):
        p = subprocess.run([str(binary), *argv], capture_output=True, text=True, env=env, timeout=15)
        assert p.returncode and "--refresh" not in p.stderr and "RelativeUrlWithoutBase" in p.stderr, (argv, p.stderr)
    print("PASS offline OMP models --cwd rejection and models --refresh grammar", flush=True)


def check_node_routing(cmd, source, uid):
    """Every command must resolve an explicit Hub destination before any node-side effect."""
    for command in COMMANDS:
        if command in SOURCE_ALIAS:
            operands = ["--source", source]
        elif command in ("nodes", "trash"):
            operands = []
        else:
            operands = [uid]
        message = cmd(command, *operands, "--node", "no-such-matrix-node", error=True)
        assert "找不到启用的节点 no-such-matrix-node" in message, (command, message)


def record_case(source, args, *, rejected=False):
    """Record only syntax and enum choices; callers have already checked the exit code."""
    import json
    path = os.environ.get("SESSIONDOCK_MATRIX_CASES")
    if not path:
        return
    words = list(map(str, args))
    options = []
    for word in words[1:]:
        if word.startswith("--") or word == "-p":
            options.append(word.partition("=")[0])
    case = {"source": source, "command": words[0], "options": sorted(set(options)),
            "result": "explicit rejection" if rejected else "receipt"}
    if "no-such-matrix-node" in words:
        case["result"] = "node routing rejection"
    if "--mode" in words:
        case["mode"] = words[words.index("--mode")+1]
    elif words[0] == "create" and len(words)>1 and words[1] in ("sdk","cli","exec"):
        case["mode"] = words[1]
    if words[0] == "trash" and len(words)>1:
        case["action"] = words[1]
    if words[0] == "queue" and len(words)>2 and words[2] in ("cancel","retry","steer"):
        case["action"] = words[2]
    with open(path,"a",encoding="utf-8") as output:
        output.write(json.dumps(case,ensure_ascii=False)+"\n")
