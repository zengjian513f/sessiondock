"""Scoped validation planning and execution for deployment and CI."""
from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import fnmatch
import json
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MODES = ("none", "affected", "full")
DOCS = ["tests/check_docs_links.py", "tests/check_agents_md.py"]
PTYHOST = ["terminal*", "lifecycle*", "native_*", "managed_*", "send_*", "private_hosts_browser",
           "live_*", "session_stop_*", "session_freeze_*", "pending_*", "bug_report_*"]
SDKHOST = ["sdkhost_*", "sdk_start_stop_browser", "sdk_loading_browser"]
# Backend module aliases; Rust checks are selected separately by package.
MODULE_SUITES = {
    "sessions": ["history_*", "sessions_*", "native_*", "codex_*",
                 "claude_*", "grok_*", "agent_*", "rewind_*",
                 "summary_projection_browser", "list_delta_browser",
                 "concurrent_views_browser", "missing_roots_browser",
                 "opencode_*", "droid_*", "kiro_*", "agy_*", "codebuddy_*", "omp_browser"],
    "terminal": ["terminal_*", "managed_*", "session_stop_*", "session_freeze_*"],
    "lifecycle": ["lifecycle_*", "send_*", "pending_*", "live_*", "session_stop_*", "session_freeze_*"],
    "hub": ["hub_*"], "hub_config": ["hub_*"], "bin": ["hub_*"],
    "search": ["search_*"], "media": ["media_*", "native_*"], "files": ["file*"],
    "delivery": ["send_*", "audit_delivery_browser", "history_queue_browser"],
    "bug_report": ["bug_report_*", "feature_report_browser"],
    "bug_report_sdk": ["bug_report_*", "feature_report_browser"],
    "audit": ["audit_*"], "metadata": ["metadata_*", "prefs_*"],
    "trash": ["trash_*", "parent_trash_browser"],
    "trash_tree": ["session_tree_delete_browser", "parent_trash_browser", "trash_interactions_browser"],
    "runtime": ["session_freeze_*", "live_*", "spawn_chronology_browser", "managed_*", "lifecycle_*", "runtime_*"],
    "bridge": ["startup_question_browser", "claude_sdk_browser", "live_*"],
    "native_replay": ["native_*"],
    "assets": ["frontend_entry_browser", "render_assets_browser", "release_version_browser", "prefs_*"],
    "syntax": ["render_assets_browser", "tool_progress_browser", "sdk_shared_ui_browser"],
    "events": ["ui_events_browser", "ssh_events_browser"],
    "exec": ["session_cli_browser", "codex_exec_nest_browser"],
    "exec_jobs": ["session_cli_browser", "codex_exec_nest_browser"],
    "file_version": ["release_version_browser"],
    "final_screen": ["terminal_final_screen_browser"],
    "fingerprint": ["history_browser", "history_pages_browser", "summary_projection_browser"],
    "health": ["legacy_browser", "runtime_log_fault_browser"],
    "integrations": ["files_browser", "session_research_browser", "project_view_browser"],
    "json_compat": ["history_browser", "summary_projection_browser"],
    "launch_parent": ["parent_trash_browser", "spawn_chronology_browser"],
    "list_sync": ["list_delta_browser", "hub_browser"],
    "log": ["server_log_browser", "runtime_log_fault_browser"],
    "model_cache": ["native_model_browser", "new_session_model_browser", "session_model_browser"],
    "native_sdk_rewinds": ["claude_explicit_rewind_browser", "droid_rewind_browser", "rewind_cli_browser"],
    "node_auth": ["hub_send_browser", "hub_browser"],
    "observe": ["page_watchdog_browser", "ui_events_browser"],
    "omp_sdk": ["omp_browser"],
    "operator_cli": ["session_cli_browser", "sdk_start_stop_browser"],
    "polls": ["idle_requests_browser", "periodic_reads_browser"],
    "project_scope": ["project_view_browser"],
    "quota_statusline": ["quotas_browser", "quota_sync_browser"],
    "relations": ["session_relations_browser", "remaining_ui_relations_browser"],
    "sdk_common": ["sdk_shared_ui_browser", "sdk_progress_browser", "sdk_start_stop_browser",
                   "sdk_loading_browser", "native_sdk_*"],
    "sdk_frames": ["sdk_shared_ui_browser", "sdk_progress_browser", "codex_sdk_browser", "native_sdk_footer_browser"],
    "sdk_resume": ["codex_sdk_checkpoint_browser", "codex_sdk_queue_browser", "kiro_fork_browser"],
    "session_address": ["session_deep_link_browser", "session_link_reveal_browser", "pending_session_link_browser"],
    "session_links": ["session_deep_link_browser", "session_link_reveal_browser", "pending_session_link_browser"],
    "storage_maintenance": ["native_sdk_queue_browser", "kiro_recovery_browser", "kiro_replay_browser"],
    "submission": ["codex_sdk_queue_browser", "native_sdk_queue_browser", "native_sdk_receipt_browser"],
    "transfer": ["session_transfer_browser", "session_transfer_sources_browser"],
}
BROAD_MODULES = {"main", "lib", "config", "security", "state", "error", "mod"}
SHARED_RUST_PACKAGES = {
    "crates/runtime_log.rs": ("sessiondock", "ptyhost", "resource-agent"),
}
SELF_SCRIPTS = {"tests/check_docs_links.py", "tests/check_agents_md.py"}
WEB_PATCH_STEMS = frozenset({"style", "app", "index"})
TEST_STATIC_SUITES = {
    "tests/fake_codex_cli.py": ["lifecycle_cli_browser", "send_native_codex_browser", "cli_menus_browser"],
    "tests/fake_conversation_cli.py": ["lifecycle_cli_browser", "send_browser"],
    "tests/fake_grok_echo.py": ["grok_send_echo_browser"],
    "tests/fake_model_cli.py": ["native_model_browser", "new_session_model_browser"],
    "tests/grok_sdk_idle_clock.c": ["grok_sdk_browser"],
}
say = lambda line: print(line, flush=True)   # noqa: E731  (progress must reach a redirected stdout live)


WEB_SUITES = {
    "codex-sdk": ["codex_sdk_*"], "quotas": ["quotas_browser"],
    "session-resources": ["process_links_browser"],
    "session-research": ["session_research_browser"], "session-info": ["session_relations_browser", "session_resources_browser"],
    "session-card": ["list_delta_browser", "sidebar_flat_scroll_browser"],
    "file": ["files_browser"], "files": ["files_browser"],
    "search-controller": ["frontend_search_state_browser"], "regex-worker": ["regex_worker_browser"],
    "term": ["terminal_browser", "terminal_grid_browser"], "term-menu": ["session_menu_refresh_browser", "session_continue_browser"],
    "page-sleep": ["page_sleep_browser"], "nodes": ["hub_browser"],
    "list-sync": ["list_delta_browser"], "groups": ["sidebar_flat_scroll_browser"],
    "header-layout": ["header_fold_browser", "toolbar_options_browser", "startup_actions_browser"],
    "popup": ["toolbar_options_browser"], "assets": ["render_assets_browser"],
    "typography": ["content_scroll_browser", "frontend_framework_browser"], "capabilities": ["legacy_browser"],
    "cli": ["cli_diagnostics_browser"], "pwa-install": ["remaining_ui_lifecycle_browser"],
    "agy-swarm": ["agy_sdk_browser"],
    "browser-audit": ["audit_browser", "content_scroll_browser", "network_recovery_browser"],
    "bug-report": ["bug_report_*", "feature_report_browser"],
    "composer": ["composer_*", "remaining_ui_composer*", "conversation_composer_visibility_browser",
                 "send_browser", "hub_composer_startup_browser"],
    "conversation-ui": ["conversation_*", "remaining_ui_conversation_browser"],
    "cycle-usage": ["agent_usage_browser", "quotas_browser"],
    "usage-ui": ["agent_usage_browser", "quotas_browser", "conversation_status_browser"],
    "list-rows": ["list_delta_browser", "sidebar_flat_scroll_browser", "sidebar_scale_browser"],
    "markdown": ["render_assets_browser", "mermaid_browser", "search_highlight_browser", "history_browser"],
    "mermaid-preview": ["mermaid_browser"],
    "message-render": ["history_browser", "history_pages_browser", "rich_tools_browser", "tool_output_browser", "search_highlight_browser"],
    "native-sdk": ["native_sdk_*", "sdk_shared_ui_browser", "sdk_progress_browser"],
    "native-sdk-controls": ["native_sdk_*", "sdk_shared_ui_browser", "sdk_progress_browser"],
    "new-session": ["new_session_*", "startup_actions_browser", "lifecycle_cli_browser"],
    "page-watchdog": ["page_watchdog_browser"],
    "watchdog-worker": ["page_watchdog_browser"],
    "path-completion": ["composer_editor_browser", "codex_sdk_compose_browser"],
    "project-view": ["project_view_browser"],
    "sdk-ui": ["sdk_shared_ui_browser", "sdk_progress_browser", "native_sdk_footer_browser", "codex_sdk_browser"],
    "search-ui": ["frontend_search_state_browser", "search_highlight_browser", "history_browser"],
    "sessiondock-ime": ["ime_browser"],
    "sidebar": ["sidebar_flat_scroll_browser", "sidebar_scale_browser", "sidebar_toggle_browser", "sidebar_zoom_browser", "list_delta_browser"],
    "web-ime": ["ime_browser"],
    "task-output": ["agy_task_output_browser", "codex_sdk_background_terminals_browser", "opencode_background_browser"],
    "tool-output-stream": ["tool_output_browser", "tool_progress_browser"],
    "transfer-ui": ["session_transfer_browser", "session_transfer_sources_browser", "transfer_fence_browser"],
    "trash-settings": ["trash_*", "parent_trash_browser", "session_tree_delete_browser",
                       "sidebar_directory_colors_browser", "prefs_migration_browser"],
    "voice-input": ["voice_input_browser"],
}
SMOKE = ["legacy_browser", "header_fold_browser", "toolbar_options_browser"]


def module_rule(path: str, names: list[str]) -> list[str]:
    parts = path.split("/")[3:]
    if parts and parts[0] == "api":
        parts = parts[1:]
    module = Path(parts[0]).stem if parts else ""
    if module in BROAD_MODULES or not module:
        return ["legacy_browser", "hub_browser", "hub_send_browser"]
    return MODULE_SUITES.get(module, [f"{module}*"])


def build_test_imports(root: Path) -> dict[str, set[str]]:
    sources = list((root / "tests").glob("*.py"))

    def parse_one(source: Path) -> tuple[str, set[str]]:
        text = source.read_text(encoding='utf-8')
        deps = re.findall(r'^\s*from\s+([\w.]+)\s+import\s', text, re.M)
        for line in re.findall(r'^\s*import\s+([^\n#]+)', text, re.M):
            deps.extend(item.strip().split()[0] for item in line.split(',') if item.strip())
        return source.stem, {name.lstrip('.').split('.')[0] for name in deps}

    with ThreadPoolExecutor(max_workers=16) as pool:
        return dict(pool.map(parse_one, sources))


def tests_rule(path: str, names: list[str], root: Path, imports: dict[str, set[str]] | None = None) -> list[str]:
    if path in SELF_SCRIPTS:
        return [path]
    if path in TEST_STATIC_SUITES:
        return TEST_STATIC_SUITES[path]
    if path.startswith('tests/fixtures/'):
        return ['cli_menus_browser']
    stem = Path(path).stem
    if stem in names:
        return [name for name in names if name == stem or name.startswith(stem + '_')]
    # Follow Python imports backwards, including transitive fixture dependencies.
    if imports is None:
        imports = build_test_imports(root)
    affected = {stem}
    while True:
        expanded = affected | {name for name, deps in imports.items() if deps & affected}
        if expanded == affected:
            break
        affected = expanded
    matched = sorted(affected & set(names))
    if matched:
        return matched
    # Skipped peer/transfer fixtures or suites map to local synthetic transfer coverage.
    if any(tok in stem for tok in ('transfer', 'move', 'clone', 'background', 'receipt_chunks',
                                   'large_manifest', 'mixed_bundle', 'prefix', 'transport',
                                   'local_recovery', 'link_lineage', 'grok_checkpoint',
                                   'claude_rewind', 'goals_native')):
        return ['session_transfer_browser', 'session_transfer_sources_browser']
    # Real-CLI suites (excluded from default sweep) and test-dir helper/reference scripts.
    if (stem.endswith(('_real', '_real_browser', '_real_fixtures'))
            or path in {'tests/agy_test_gateway.py', 'tests/codex_sdk_windows_fixtures.py',
                        'tests/docs_index.py', 'tests/env_reference.py', 'tests/error_codes.py',
                        'tests/meta_import.py', 'tests/module_map.py', 'tests/route_ledger.py',
                        'tests/run_functional_review.py', 'tests/functional_operations.json',
                        'tests/sse_fixtures.py'}):
        return DOCS
    return []


def web_rule(path: str, patch: str) -> list[str]:
    stem = Path(path).stem
    if stem.startswith('codex-sdk'):
        return WEB_SUITES['codex-sdk']
    if stem in WEB_SUITES:
        return WEB_SUITES[stem]
    if stem in WEB_PATCH_STEMS:
        # Shared files can change one surface. Use changed lines, not context lines.
        lines = [line[1:] for line in patch.splitlines() if line[:1] in {'+', '-'}
                 and not line.startswith(('+++', '---'))]
        if lines and all(not line.strip() or 'sdk-' in line or 'CodexSdk' in line for line in lines):
            return WEB_SUITES['codex-sdk']
        if lines and all(not line.strip() or 'quota' in line.lower() for line in lines):
            return WEB_SUITES['quotas']
        return SMOKE
    if path.startswith('web/grid/'):
        return ['terminal_grid_browser', 'terminal_reflow_browser']
    if path.startswith(('web/icons/', 'web/fonts/')):
        return SMOKE
    if path.startswith('web/vendor/'):
        return ['render_assets_browser', 'terminal_browser']
    if path.endswith('.webmanifest'):
        return SMOKE
    return []


def rule_for(path: str, names: list[str], root: Path = ROOT, patch: str = '',
             *, test_imports: dict[str, set[str]] | None = None) -> tuple[str, list[str]]:
    if path.endswith('.md') or path in {'.gitignore', '.gitattributes', '.editorconfig', 'LICENSE', 'NOTICE'}:
        return 'docs', DOCS
    if path.startswith('web/'):
        return 'frontend', web_rule(path, patch)
    if path.startswith('tools/agent_usage'):
        return 'usage collector', ['agent_usage_browser']
    if path.startswith('reference/'):
        return 'reference', ['brand_names_check', *DOCS]
    if path.startswith('tests/'):
        return 'test dependencies', tests_rule(path, names, root, test_imports)
    if path.startswith(('crates/ptyhost/', 'crates/ptyhost-client/', 'crates/ptyhost-screen/')):
        return 'ptyhost', PTYHOST
    if path.startswith(('crates/sdkhost/', 'crates/sdkhost-client/')):
        return 'sdkhost', SDKHOST
    if path.startswith(('crates/resource-agent/', 'crates/process-links/')):
        return 'collector', ['process_links_browser']
    if path.startswith('crates/sessiondock/src/'):
        return 'module', module_rule(path, names)
    if path.startswith('crates/'):
        return 'crate integration', ['legacy_browser', 'hub_browser']
    if path in {'Cargo.toml', 'Cargo.lock'}:
        return 'workspace', ['legacy_browser', 'hub_browser', 'terminal_browser']
    if path.startswith('deploy/') and path.endswith(('.service', '.mount')):
        return 'runtime configuration', ['process_links_browser', 'deploy/check.py']
    if path.startswith(('deploy/', '.github/', 'public/')):
        return 'tooling/config', DOCS + ['deploy/check.py']
    return 'unmapped', []


def resolve(targets: list[str], names: list[str], root: Path = ROOT) -> tuple[set[str], set[str]]:
    """-> (suite names, script paths, full).  A script whose stem is a suite runs as that suite."""
    suites: set[str] = set()
    scripts: set[str] = set()
    for t in targets:
        if "/" not in t:
            suites.update(fnmatch.filter(names, t))
        elif Path(t).stem in names:
            suites.add(Path(t).stem)
        elif (root / t).is_file():
            scripts.add(t)
    return suites, scripts


def plan_for(mode: str, changed: list[str], names: list[str], *, root: Path = ROOT,
             suites: list[str] | None = None, patches: dict[str, str] | None = None) -> dict:
    unknown = set(suites or []) - set(names)
    if unknown:
        raise ValueError('unknown suites: ' + ', '.join(sorted(unknown)))
    plan = {"mode": mode, "changed": list(changed), "suites": [], "scripts": [],
            "full": mode == "full", "rules": {}, "unmapped": [], "packages": []}
    selected, scripts, packages = set(), set(), set()
    test_imports: dict[str, set[str]] | None = None
    for path in changed if mode == 'affected' else []:
        if path.startswith('tests/') and test_imports is None:
            if (path not in SELF_SCRIPTS and path not in TEST_STATIC_SUITES
                    and not path.startswith('tests/fixtures/') and Path(path).stem not in names):
                test_imports = build_test_imports(root)
        plan['rules'][path], targets = rule_for(path, names, root, (patches or {}).get(path, ''),
                                                test_imports=test_imports)
        matched, extra = resolve(targets, names, root)
        selected |= matched
        scripts |= extra
        if not matched and not extra:
            plan['unmapped'].append(path)
        if path in SHARED_RUST_PACKAGES:
            packages.update(SHARED_RUST_PACKAGES[path])
        elif path.startswith('crates/'):
            packages.add(path.split('/')[1])
        elif path in {'Cargo.toml', 'Cargo.lock'}:
            packages.update(['sessiondock', 'ptyhost', 'ptyhost-client', 'sdkhost', 'sdkhost-client'])
    if suites:
        selected = set(suites)
        plan['unmapped'] = []
    plan['suites'], plan['scripts'], plan['packages'] = sorted(selected), sorted(scripts), sorted(packages)
    return plan


# -- git ---------------------------------------------------------------------------------
def git(*args: str, check: bool = True) -> str:
    p = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True, timeout=60, check=check)
    return p.stdout.rstrip("\r\n") if p.returncode == 0 else ""


def commit_of(ref: str) -> str | None:
    return git("rev-parse", "--verify", "-q", f"{ref}^{{commit}}", check=False) or None


def resolve_base(explicit: str | None, markers: dict[str, str | None], head: str = "HEAD") -> tuple[str, str]:
    """-> (full sha, how).  markers: target name -> etc/deployed-commit text (or None)."""
    if explicit:
        if not (sha := commit_of(explicit)):
            raise ValueError(f"--test-base {explicit!r} is not a commit in this checkout")
        return sha, f"--test-base {explicit}"
    behind: list[tuple[int, str, str]] = []
    for name, text in markers.items():
        tok = ((text or "").split() or [""])[0]
        if re.fullmatch(r"[0-9a-f]{7,40}", tok) and (sha := commit_of(tok)):
            behind.append((int(git("rev-list", "--count", f"{sha}..{head}")), sha, name))
    if behind:
        n, sha, name = max(behind)
        return sha, f"oldest etc/deployed-commit marker ({name}, {n} commits behind HEAD)"
    if sha := commit_of(f"{head}~1"):
        return sha, "parent of release commit (no deployment marker)"
    # Empty Git tree for an initial commit; no silent origin/main == HEAD diff.
    empty = subprocess.run(['git', 'hash-object', '-t', 'tree', '--stdin'], input='',
                           cwd=ROOT, capture_output=True, text=True, check=True, timeout=30).stdout.strip()
    return empty, 'empty tree (initial commit)'


def changed_files(base: str, included: list[str], head: str = "HEAD") -> list[str]:
    """Files changed since `base` in the stage: committed ones plus the
    uncommitted files the build named with --allow-dirty."""
    files = set(git("diff", "--name-only", base, head).splitlines())
    files.update(included)
    return sorted(f for f in files if f)


def list_suites(binary: str, root: Path = ROOT) -> list[str]:
    """Suite names from `run_validation.py --list` (real suites are excluded there by default)."""
    out = subprocess.run([sys.executable, str(root / "tests/run_validation.py"), "--list", "--binary", binary], cwd=root,
                         capture_output=True, text=True, timeout=120, check=True).stdout
    return [ln.split()[0] for ln in out.splitlines() if ln.strip() and not ln.endswith(" suites")]


# -- reporting and running -------------------------------------------------------------
def print_plan(plan: dict, base: str | None, how: str, out=say) -> None:
    out(f"test gate: mode={plan['mode']}" + (f"  base {base[:12]} ({how})" if base else ""))
    if plan["mode"] != "affected":
        return
    out(f"changed files ({len(plan['changed'])}):")
    for path in plan["changed"][:20]:
        out(f"  {path}  [{plan['rules'].get(path, '')}]")
    out(f"  ... and {len(plan['changed']) - 20} more") if len(plan["changed"]) > 20 else None
    if plan["full"]:
        out("selected: explicit full sweep")
    else:
        out(f"selected suites ({len(plan['suites'])}): {', '.join(plan['suites']) or '-'}")
        out(f"extra scripts: {', '.join(plan['scripts']) or '-'}")


def stream(argv: list[str], log, deadline: float, out=say, *, root: Path = ROOT, env=None) -> int | None:
    """Run argv, echo every line and append it to `log`; None when the deadline killed it."""
    out("$ " + " ".join(argv))
    log.write("$ " + " ".join(argv) + "\n")
    proc = subprocess.Popen(argv, cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            text=True, bufsize=1)
    fired: list[bool] = []
    timer = threading.Timer(max(0.0, deadline - time.monotonic()), lambda: (fired.append(True), proc.kill()))
    timer.start()
    try:
        for line in proc.stdout:
            out(line.rstrip("\n"))
            log.write(line)
            log.flush()
        return None if fired else proc.wait()
    finally:
        timer.cancel()


def failed_suites(json_path: Path, log_path: Path) -> list[tuple[str, str]]:
    try:
        rows = json.loads(json_path.read_text(encoding="utf-8")).get("results") or []
    except (OSError, ValueError):
        rows = []
    bad = [(r["name"], r.get("log") or str(log_path)) for r in rows if r.get("status") in {"FAIL", "TIMEOUT"}]
    return bad or [("run_validation (non-zero exit, see log)", str(log_path))]


def run(plan: dict, binary: str, stage: Path, timeout: float, out=say, *, root: Path = ROOT, cargo="cargo", env=None) -> dict:
    """Execute the plan -> {"result": passed|failed|timeout|skipped, "failed": [(name, log)], "log"}."""
    log_path, json_path = stage / "logs" / "tests.log", stage / "logs" / "tests.json"
    log_path.parent.mkdir(parents=True, exist_ok=True)
    res = {"result": "skipped", "failed": [], "log": str(log_path)}
    if plan["mode"] == "none":
        out("tests skipped by --test none")
        return res
    if plan.get('unmapped'):
        out('select --test-suites for unmapped paths: ' + ', '.join(plan['unmapped']))
        return dict(res, result='unmapped', failed=[('unmapped paths', str(log_path))])
    cmds: list[tuple[str, list[str]]] = []
    if plan.get('packages') and not plan['full']:
        flags = [arg for pkg in plan['packages'] for arg in ('-p', pkg)]
        cmds += [('fmt', [cargo, 'fmt', *flags, '--check']),
                 ('clippy', [cargo, 'clippy', *flags, '--all-targets', '--locked', '--', '-D', 'warnings'])]
    if plan["full"] or plan["suites"]:
        argv = [sys.executable, str(root / "tests/run_validation.py"), "--binary", binary, "--log-dir",
                str(stage / "logs" / "validation"), "--json", str(json_path),
                "--web-dir", str((stage / "web").resolve())]
        cmds.append(("run_validation", argv + ([] if plan["full"] else ["--only", ",".join(plan["suites"])])))
    cmds += [(s, [sys.executable, s]) for s in plan["scripts"]]
    if not cmds:
        out("no suite maps to these changes; nothing to test")
        return dict(res, result="not-needed")
    deadline = time.monotonic() + timeout
    with log_path.open("a", encoding="utf-8") as log:
        for label, argv in cmds:
            rc = stream(argv, log, deadline, out, root=root, env=env)
            if rc is None:
                res["failed"].append((f"{label} (killed by --test-timeout {timeout:.0f}s)", str(log_path)))
                return dict(res, result="timeout")
            if rc != 0:
                res["failed"] += failed_suites(json_path, log_path) if label == "run_validation" \
                    else [(label, str(log_path))]
    res["result"] = "failed" if res["failed"] else "passed"
    return res
