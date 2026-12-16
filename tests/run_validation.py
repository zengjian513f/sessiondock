#!/usr/bin/env python3
"""Validation runner for the sessiondock workspace.

Replaces ad-hoc shell scripts. Discovers the headless Chromium browser
suites (plus the source-tree brand check) at runtime after the fixed Rust
checks (fmt, clippy, Windows check, release build). The repository has no
unit tests, HTTP-only suites or Python-oracle tools; validation is by browser
suites. Never runs paid CLIs (``*_real`` needs ``--include-real``) or touches
production data; the underlying tests use synthetic fixtures and loopback
listeners only.

Suites run in parallel (``--jobs``, default 8): the Rust checks as lanes that
share no cargo build directory (clippy; release build; Windows check; fmt),
then every Python suite through a worker pool — each suite
already picks its own loopback port and temp directories. A suite marked
``# run_validation: serial`` near its top runs alone after the pool (timing
assertions that must not share the machine). ``--jobs 1`` is the old serial
order.
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from datetime import datetime

from frontend_paths import frontend_dir
from claude_browser_plan import OPERATIONS as CLAUDE_OPERATIONS, SUITE_ARGS as CLAUDE_ARGS

ROOT = Path(__file__).resolve().parents[1]
SKIP_PY = {"run_validation.py"}
MAIN_RE = re.compile(r"""if\s+__name__\s*==\s*['"]__main__['"]""")
SCREENSHOTS_REQUIRED_RE = re.compile(r"""add_argument\([^)]*['"]--screenshots['"][^)]*required\s*=\s*True""", re.S)
WAIT_TIMEOUT_RE = re.compile(r"""wait_for_timeout\(\s*([0-9]+(?:\.[0-9]+)?)\s*\)""")
SLEEP_RE = re.compile(r"""\btime\.sleep\(\s*([0-9]+(?:\.[0-9]+)?)\s*\)""")
# Report/utility scripts opt out with this exact comment line near their top.
SKIP_MARK = "# run_validation: skip"
# Suites that must not share the machine with other suites (timing assertions).
SERIAL_MARK = "# run_validation: serial"
# Rust checks that may run at the same time: each lane owns one cargo build
# directory (target/debug, target/release, target/<triple>) or none.
RUST_LANES = [["cargo_clippy"], ["cargo_build"], ["cargo_check_windows"], ["cargo_fmt"]]

# name, argv, kind, timeout seconds, tags
RUST = [
    ("cargo_fmt", ["cargo", "fmt", "--all", "--check"], "rust", 120, ("rust",)),
    ("cargo_clippy", ["cargo", "clippy", "--workspace", "--all-targets",
                      "--locked", "--", "-D", "warnings"], "rust", 900, ("rust",)),
    ("cargo_check_windows", ["cargo", *([] if os.name == "nt" else ["xwin"]), "check", "--workspace", "--all-targets",
                             "--target", "x86_64-pc-windows-msvc", "--locked"], "rust", 900, ("rust",)),
    ("cargo_build", ["cargo", "build", "--release", "-p", "sessiondock", "--locked"], "rust", 900, ("rust",)),
]


def estimate_wait_weight(text):
    """Estimate literal test wait seconds for longest-first scheduling (ignoring child-process sleepers)."""
    total = 0.0
    for line in text.splitlines():
        if "Popen(" in line or "'-c'" in line or '"-c"' in line:
            continue
        for match in WAIT_TIMEOUT_RE.findall(line):
            val = float(match) / 1000.0
            if val >= 1.0:
                total += val
        for match in SLEEP_RE.findall(line):
            val = float(match)
            if val >= 1.0:
                total += val
    return total


def csv(value):
    return [part.strip() for part in (value or "").split(",") if part.strip()]


def has_flag(text, flag):
    return f"'{flag}'" in text or f'"{flag}"' in text


def find_chromium():
    found = []
    for chrome in (Path.home() / ".cache/ms-playwright").glob("chromium-*/chrome-linux64/chrome"):
        if not chrome.is_file():
            continue
        try:
            found.append((int(chrome.parent.parent.name.split("-", 1)[1]), chrome))
        except ValueError:
            found.append((0, chrome))
    return str(max(found)[1]) if found else None


def suites(binary):
    """Build the declarative SUITES list: rust, then python."""
    items = []
    for name, argv, kind, timeout, tags in RUST:
        items.append({"name": name, "argv": argv, "kind": kind, "timeout": timeout, "tags": tags})

    for path in sorted((ROOT / "tests").glob("*.py")):
        if path.name in SKIP_PY:
            continue
        text = path.read_text(encoding="utf-8")
        if not MAIN_RE.search(text) or SKIP_MARK in text.splitlines()[:40]:
            continue
        rel = str(path.relative_to(ROOT))
        argv = [sys.executable, rel]
        head = text.splitlines()[:40]
        serial = SERIAL_MARK in head
        browser = "playwright" in text
        # A "*_real" (or "*_real_browser") suite spawns a real CLI: operator
        # tier, out of the routine sweep unless --include-real (they need the
        # operator's CLI installs or logins, may cost money and are timing
        # sensitive).
        real = path.stem.endswith(("_real", "_real_browser"))
        if has_flag(text, "--browser"):
            argv.append("--browser")
        if has_flag(text, "--binary"):
            argv += ["--binary", binary]
        item = {"name": path.stem, "argv": argv, "kind": "python", "timeout": 900,
                "tags": ("python",), "serial": serial, "browser": browser,
                "screenshots": has_flag(text, "--screenshots"),
                "screenshots_required": bool(SCREENSHOTS_REQUIRED_RE.search(text)),
                "host_binary": has_flag(text, "--host-binary"),
                "hub_binary": has_flag(text, "--hub-binary"),
                "real": real, "binary": binary, "size": len(text),
                "wait_weight": estimate_wait_weight(text) if browser else 0.0,
                "output_dir": has_flag(text, "--output") and path.stem != "terminal_rtt_browser"}
        items.append(item)
        if path.name == "lifecycle_browser.py":
            # Same binary and environment as the ordinary entry, plus the mode flag.
            items.append({**item, "name": "lifecycle_browser_native_binding",
                          "argv": [*argv, "--native-binding"]})
    return items


def index_label(i, n):
    return f"[{i:{max(3, len(str(n)))}d}/{n}]"


def tail(path, n=15):
    try:
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return []
    return lines[-n:]


def load_durations(path):
    try:
        rows = json.loads(Path(path).read_text(encoding="utf-8")).get("results") or []
    except (OSError, ValueError):
        return {}
    return {row["name"]: float(row["elapsed_s"]) for row in rows
            if row.get("name") and isinstance(row.get("elapsed_s"), (int, float))}


def run_one(suite, env, log_dir, scale):
    log = log_dir / f"{suite['name']}.log"
    timeout = suite["timeout"] * scale
    started = time.monotonic()
    try:
        with log.open("wb") as fh:
            with subprocess.Popen(suite["argv"], cwd=ROOT, env=env,
                                  stdout=fh, stderr=subprocess.STDOUT) as proc:
                try:
                    proc.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    # Test-owned ptyhosts outlive the web server. Let fixture
                    # finally blocks stop them before resorting to SIGKILL.
                    proc.terminate()
                    try:
                        proc.wait(timeout=20)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()
                    raise
    except subprocess.TimeoutExpired:
        with log.open("ab") as fh:
            fh.write(b"\nTIMEOUT\n")
        return "TIMEOUT", time.monotonic() - started, "TIMEOUT"
    except OSError as exc:
        log.write_text(f"{exc}\n", encoding="utf-8")
        return "FAIL", time.monotonic() - started, str(exc)
    elapsed = time.monotonic() - started
    if proc.returncode == 0:
        return "PASS", elapsed, None
    return "FAIL", elapsed, f"exit {proc.returncode}"


def prepare_env(suite, base, chrome, hook_dir=None):
    env = dict(base)
    if suite.get("binary"):
        env["SESSIONDOCK_TEST_BINARY"] = str(Path(suite["binary"]).resolve())
    kind = suite["kind"]
    if kind == "python" and chrome and not env.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
        env["PLAYWRIGHT_CHROMIUM_EXECUTABLE"] = chrome
    if kind == "python" and suite.get("browser") and hook_dir and env.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
        existing = env.get("PYTHONPATH", "")
        env["PYTHONPATH"] = f"{hook_dir}{os.pathsep}{existing}" if existing else str(hook_dir)
    # A broken physical Vulkan device can stop Chromium's animation frames,
    # which makes Playwright wait forever for otherwise stable click targets.
    # Browser suites test UI behavior, so prefer the distro software ICD when
    # it is available; explicit operator settings still win.
    software_vulkan = Path("/usr/share/vulkan/icd.d/lvp_icd.json")
    if suite.get("browser") and software_vulkan.is_file():
        env.setdefault("VK_ICD_FILENAMES", str(software_vulkan))
    return env


def create_chromium_hook_dir(parent):
    hook_dir = tempfile.TemporaryDirectory(prefix="sd-pyhook-", dir=parent)
    tests_dir = str((ROOT / "tests").resolve())
    (Path(hook_dir.name) / "sitecustomize.py").write_text(
        f"import sys\n"
        f"if {tests_dir!r} not in sys.path:\n"
        f"    sys.path.insert(0, {tests_dir!r})\n"
        f"try:\n"
        f"    import browser_runtime\n"
        f"    browser_runtime.install_chromium_hook()\n"
        f"except Exception:\n"
        f"    pass\n",
        encoding="utf-8",
    )
    return hook_dir


def dump_json(path, payload):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")


def failed_names(path):
    rows = json.loads(Path(path).read_text(encoding="utf-8")).get("results") or []
    return {row["name"] for row in rows if row.get("status") in {"FAIL", "TIMEOUT"}}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--only", default="", help="NAME[,NAME…]")
    parser.add_argument("--skip", default="", help="NAME[,NAME…]")
    parser.add_argument("--claude-code", action="store_true",
                        help="run the synthetic browsers for Claude Code operations")
    parser.add_argument("--tags", default="rust,python")
    parser.add_argument("--list", action="store_true", help="print the resolved plan and exit")
    parser.add_argument("--log-dir", type=Path)
    parser.add_argument("--timeout-scale", type=float, default=1.0)
    parser.add_argument("--keep-going", action="store_true")
    parser.add_argument("--binary", default="target/release/sessiondock")
    parser.add_argument("--web-dir", type=Path,
                        help="validate this already-built frontend without rebuilding workspace assets")
    parser.add_argument("--json", type=Path, metavar="PATH")
    parser.add_argument("--rerun-failed", type=Path, metavar="PATH")
    parser.add_argument("--order-from", type=Path, metavar="PATH",
                        help="schedule browser suites longest-first using elapsed_s from a prior JSON report")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--jobs", type=int, default=8,
                        help="parallel non-browser suites (Rust lanes + Python pool); 1 = serial")
    parser.add_argument("--browser-jobs", type=int, default=3,
                        help="parallel browser (Chromium) suites; kept low to avoid render contention")
    parser.add_argument("--include-real", action="store_true",
                        help="also run the *_real paid-CLI operator suites (excluded by default)")
    parser.add_argument("--real-only", action="store_true",
                        help="run only the *_real paid-CLI suites: the release acceptance step (docs/release.md)")
    args = parser.parse_args(argv)
    env = os.environ.copy()
    prebuilt_web = args.web_dir or env.get("SESSIONDOCK_TEST_WEB_DIR")
    selected_web = Path(prebuilt_web).resolve() if prebuilt_web else frontend_dir()
    env["SESSIONDOCK_TEST_WEB_DIR"] = str(selected_web)

    wanted = set(csv(args.tags))
    only = set(csv(args.only)) or None
    skipped = set(csv(args.skip))
    discovered = suites(args.binary)
    if args.claude_code:
        named = {name for operations in CLAUDE_OPERATIONS.values() for name in operations}
        missing = named - {suite["name"] for suite in discovered if not suite.get("real")}
        if missing:
            parser.error("missing synthetic Claude Code suites: " + ", ".join(sorted(missing)))
        only = named if only is None else only & named
    plan = []
    for suite in discovered:
        if wanted.isdisjoint(suite["tags"]):
            continue
        if only is not None and suite["name"] not in only:
            continue
        if suite["name"] in skipped:
            continue
        if suite.get("real") and not (args.include_real or args.real_only):
            continue
        if args.real_only and not suite.get("real"):
            continue
        if args.claude_code:
            suite["argv"] += CLAUDE_ARGS.get(suite["name"], ())
            if suite["host_binary"]:
                host_binary = Path(args.binary).resolve().with_name("ptyhost")
                if not host_binary.is_file():
                    host_binary = ROOT / "target/debug/ptyhost"
                suite["argv"] += ["--host-binary", str(host_binary)]
            if suite["hub_binary"]:
                hub_binary = Path(args.binary).resolve().with_name("sessiondock-hub")
                if hub_binary.is_file():
                    suite["argv"] += ["--hub-binary", str(hub_binary)]
        plan.append(suite)

    if args.rerun_failed:
        rerun = failed_names(args.rerun_failed)
        plan = [suite for suite in plan if suite["name"] in rerun]
        if not plan:
            print("no failed suites to rerun")
            return 0

    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    log_dir = args.log_dir or (ROOT / "target/validation" / stamp)
    for suite in plan:
        if suite.get("output_dir"):
            suite["argv"] += ["--output", str((log_dir / (suite["name"] + "-artifacts")).resolve())]
        elif suite.get("screenshots_required") or (args.claude_code and suite.get("screenshots")):
            suite["argv"] += ["--screenshots", str((log_dir / (suite["name"] + "-screenshots")).resolve())]

    if args.list:
        print(f"frontend: {selected_web}")
        for suite in plan:
            print(f"{suite['name']:<36} {suite['kind']:<7} {suite['timeout']:4d}s  {shlex.join(suite['argv'])}")
        print(f"{len(plan)} suites")
        if args.json:
            dump_json(args.json, {**({"operations": CLAUDE_OPERATIONS} if args.claude_code else {}),
                                  "plan": [{"name": s["name"], "kind": s["kind"],
                                            "timeout": s["timeout"], "argv": s["argv"]} for s in plan]})
        return 0

    log_dir.mkdir(parents=True, exist_ok=True)
    started = datetime.now().astimezone().isoformat()
    wall_started = time.monotonic()
    if args.json:
        dump_json(args.json, {"status": "running", "started": started,
            "plan": [suite["name"] for suite in plan], "results": [], "exit_code": None})

    if not shutil.which("cargo", path=env.get("PATH", "")):
        cargo_bin = Path.home() / ".cargo/bin"
        if cargo_bin.is_dir():
            env["PATH"] = str(cargo_bin) + os.pathsep + env.get("PATH", "")
    chrome = find_chromium()
    hook_dir = create_chromium_hook_dir(log_dir) if not args.dry_run else None

    print(f"frontend: {selected_web}", flush=True)

    n = len(plan)
    outcome = {}                                  # name -> (status, elapsed, reason)
    stop = threading.Event()                      # set on the first failure unless --keep-going
    lock = threading.Lock()
    order = {suite["name"]: i for i, suite in enumerate(plan, 1)}

    def execute(suite):
        idx = index_label(order[suite["name"]], n)
        if stop.is_set():
            # Stopped after an earlier failure: report the suite as not run.
            with lock:
                outcome[suite["name"]] = ("SKIP", 0.0, "not run: stopped after an earlier failure")
            return
        with lock:
            print(f"{idx} START {suite['name']}", flush=True)
        if args.dry_run:
            status, elapsed, reason = "DRY", 0.0, None
        else:
            status, elapsed, reason = run_one(suite, prepare_env(suite, env, chrome, hook_dir.name if hook_dir else None),
                                              log_dir, args.timeout_scale)
        with lock:
            extra = f"  {reason}" if reason else ""
            time_s = "" if status == "SKIP" else f"  {elapsed:.1f}s"
            print(f"{idx} {status:<7} {suite['name']}{time_s}{extra}", flush=True)
            if status in {"FAIL", "TIMEOUT"}:
                for line in tail(log_dir / f"{suite['name']}.log"):
                    print(f"    {line}")
                if not args.keep_going:
                    stop.set()
            outcome[suite["name"]] = (status, elapsed, reason)

    def lane(suites_in_lane):
        for suite in suites_in_lane:
            execute(suite)

    jobs = max(1, args.jobs)
    if jobs == 1:
        args.browser_jobs = 1
    rust = [suite for suite in plan if suite["kind"] == "rust"]
    pooled = [suite for suite in plan if suite["kind"] != "rust" and not suite.get("serial")]
    serial = [suite for suite in plan if suite["kind"] != "rust" and suite.get("serial")]
    try:
        if jobs == 1:
            lane(plan)
        else:
            by_name = {suite["name"]: suite for suite in rust}
            lanes = [[by_name[name] for name in names if name in by_name] for names in RUST_LANES]
            lanes = [group for group in lanes if group]
            with ThreadPoolExecutor(max_workers=max(1, len(lanes))) as pool:
                list(pool.map(lane, lanes))
            headless = [suite for suite in pooled if not suite.get("browser")]
            browsers = [suite for suite in pooled if suite.get("browser")]
            durations = load_durations(args.order_from) if args.order_from else {}
            if len(browsers) > 1 and args.browser_jobs > 1:
                if durations:
                    browsers.sort(key=lambda s: (-durations.get(s["name"], -1.0), -s.get("wait_weight", 0.0), -s.get("size", 0), s["name"]))
                else:
                    browsers.sort(key=lambda s: (-s.get("wait_weight", 0.0), -s.get("size", 0), s["name"]))
            with ThreadPoolExecutor(max_workers=jobs + args.browser_jobs) as pool:
                futures = [pool.submit(execute, suite) for suite in headless]
                # A separate, smaller lane keeps at most browser_jobs Chromiums up:
                # 8-wide Chromium contention makes click/visibility waits flake.
                def browser_lane():
                    with ThreadPoolExecutor(max_workers=args.browser_jobs) as bp:
                        list(bp.map(execute, browsers))
                futures.append(pool.submit(browser_lane))
                for future in futures:
                    future.result()
            lane(serial)
    finally:
        if hook_dir is not None:
            hook_dir.cleanup()

    wall_elapsed = time.monotonic() - wall_started
    results = [(suite, *outcome[suite["name"]]) for suite in plan if suite["name"] in outcome]
    failed = any(status in {"FAIL", "TIMEOUT"} for _, status, _, _ in results)

    width = max((len(s["name"]) for s, *_ in results), default=4)
    counts = {"PASS": 0, "FAIL": 0, "TIMEOUT": 0, "SKIP": 0}
    print()
    print("summary")
    for suite, status, elapsed, reason in results:
        counts[status] = counts.get(status, 0) + 1
        extra = f"  {reason}" if reason else ""
        time_s = "" if status == "SKIP" else f"{elapsed:8.1f}s"
        print(f"  {suite['name']:<{width}}  {status:<7}{time_s}{extra}")
    dry = f", {counts['DRY']} dry" if counts.get("DRY") else ""
    sum_elapsed = sum(el for _, st, el, _ in results if st != "SKIP")
    print(f"  {len(results)} suites: {counts['PASS']} passed, {counts['FAIL']} failed, "
          f"{counts['TIMEOUT']} timeout, {counts['SKIP']} skipped{dry} "
          f"(wall {wall_elapsed:.1f}s, sum {sum_elapsed:.1f}s)")
    timed = sorted(((el, s["name"], st) for s, st, el, _ in results if st not in {"SKIP", "DRY"}), reverse=True)
    if len(timed) > 1:
        print("  slowest (top 10):")
        for el, name, st in timed[:10]:
            print(f"    {el:7.1f}s  {name} ({st})")
    print(f"  logs: {log_dir}")
    exit_code = 1 if failed else 0
    if args.json:
        json_counts = {k: counts.get(k, 0) for k in ("PASS", "FAIL", "TIMEOUT", "SKIP")}
        if counts.get("DRY"):
            json_counts["DRY"] = counts["DRY"]
        dump_json(args.json, {
            "started": started,
            "finished": datetime.now().astimezone().isoformat(),
            "wall_elapsed_s": round(wall_elapsed, 3),
            "sum_elapsed_s": round(sum_elapsed, 3),
            "log_dir": str(log_dir),
            "plan": [s["name"] for s in plan],
            **({"operations": CLAUDE_OPERATIONS} if args.claude_code else {}),
            "results": [{"name": s["name"], "kind": s["kind"], "status": st, "elapsed_s": el,
                         "reason": rs, "log": str(log_dir / f"{s['name']}.log")}
                        for s, st, el, rs in results],
            "counts": json_counts,
            "exit_code": exit_code,
        })
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
