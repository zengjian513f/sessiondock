# Choosing and running validation

Choose a [validation scope](#when-to-run-which-tier) and check [prerequisites](#prerequisites).
Use the runner to see the actual commands for this checkout. The [suite guide](validation-suites.md) groups
scenarios by behavior. [Real CLI](#real-cli) and [SSH peers](#ssh-peer-migration) require separate planning.

```sh
python3 tests/run_validation.py            # --jobs 8, --browser-jobs 3 by default
python3 tests/run_validation.py --jobs 1   # fully serial (browser jobs forced to 1)
python3 tests/run_validation.py --list
python3 tests/run_validation.py --real-only --list
python3 tests/run_validation.py --tags rust
python3 tests/run_validation.py --only legacy_browser
```

Filters include `--only`, `--skip` and `--tags` (default `rust,python`). Add `--dry-run` to
preview a selection. Logs go under `target/validation/<stamp>/`. Without `--keep-going`,
unstarted suites after a failure are marked `SKIP`. Rust lanes precede the Python and
Chromium pools (`--jobs 8` and `--browser-jobs 3`). The first 40 lines of a suite can
mark it `# run_validation: serial` to run alone after the pools. `--jobs 1` serializes all lanes.

## When to run which tier

Validation scope and delivery requirements are defined in
[AGENTS.md](../AGENTS.md#validation). Select suites by changed behavior and
shared dependencies; use a compatible binary for frontend-only work. Full
sweeps are for release acceptance or justified cross-cutting changes.

All UI changes also follow the global `references/web-ui.md` rule: interact
with the final page, personally inspect the whole page, and cover affected
sources and relevant combined states. A screenshot file or a passing DOM
assertion alone does not establish visual acceptance. See the
[developer workflow](runbook-dev.md#修改前验收与交付) and [SDK UI contract](sdk-ui.md).
Record actual final-version checks and limitations; do not change an expected
result before confirming the current contract and intended behavior.

The frontend `web/` is served as committed and needs no build.
`--web-dir` (or `SESSIONDOCK_TEST_WEB_DIR`) points the browser suites at another
frontend directory.

### Browser fixtures and teardown

Shared browser helpers live in [`browser_runtime.py`](../tests/browser_runtime.py);
asynchronous polling awaits the resolved condition within the original deadline.

Tests that launch detached ptyhost sessions must stop their private hosts before
removing the temporary directory, including after assertion failures. Stopping
the web server intentionally preserves those sessions. Use the guarded
`private_hosts(root)` context in [private_hosts.py](../tests/private_hosts.py),
inside `TemporaryDirectory` and outside the browser and all server instances.
It survives service restarts, cleans up on success, assertion failure and SIGTERM,
and verifies socket removal and, on Linux, host/CLI process exit. The validation
runner sends SIGTERM on timeout and allows 20 seconds for teardown before a hard
kill; the suite still reports TIMEOUT. SIGKILL cannot run teardown.
[private_hosts_browser.py](../tests/private_hosts_browser.py) exercises
these exits with a browser-created fake CLI. The helper also exports
`cleanup_hosts(root)` for existing explicit teardown paths. Private CLI processes must not leak after a suite exits.

### Real CLI

Suites named `*_real` or `*_real_browser` require explicit selection. Use `--include-real`
to include them or `--real-only` to select just these suites. Direct invocation is also
opt-in. Check requirements before execution, including any SSH peer, local gateway or
CLI login. See [release acceptance](release.md#release-acceptance).

The runner discovers `kiro_sdk_real_browser` but cannot supply its required
temporary authentication file, CLI path and model. Exclude it from a batch with
`--skip kiro_sdk_real_browser`. For an authorized real run, select an available
model per the [Kiro contract](kiro-sdk.md#验收入口与证据边界) and invoke it directly.

```sh
python3 tests/kiro_sdk_real_browser.py --auth-environment "$isolated_login" \
  --kiro "$kiro_binary" --model "$kiro_model" --screenshots "$evidence_dir"
```

## Prerequisites

- `cargo` on `PATH`; the runner prepends `~/.cargo/bin` when needed
- For the MSVC check on Linux/macOS, install `cargo-xwin` with
  `cargo install cargo-xwin --locked`, plus LLVM (`clang-cl`, `llvm-lib`,
  `lld-link`) on `PATH`. If the distro installs only `clang`, a `clang-cl`
  symlink to it selects its MSVC driver. `cargo xwin check` downloads and
  caches the Microsoft CRT/SDK and compiles bundled C dependencies; it does
  not skip SQLite compilation. See the [cargo-xwin instructions](https://github.com/rust-cross/cargo-xwin).
- Release `target/release/sessiondock` for browser suites that take `--binary`
  (the runner's `cargo_build` suite produces it first)
- Built `target/debug/ptyhost` for terminal, lifecycle, and host suites
- A matching [SDK host](sdkhost.md) for SDK suites, normally next to the test node binary
- Python with `playwright` installed; child suites use the runner's interpreter
- Playwright Chromium installed under `~/.cache/ms-playwright/chromium-*` via
  `PLAYWRIGHT_CHROMIUM_EXECUTABLE` (unset: highest `chromium-*` under that cache)

Use synthetic fixtures, private temporary homes and loopback listeners. For real
CLI model and effort selection follow [AGENTS.md](../AGENTS.md#scope-and-boundaries).
Verify the actual model, preserve everyday defaults and report missing prerequisites.
A cross-compile provides no Windows runtime coverage.

Windows 实机通过 OpenSSH 构建时，不得调用 `%USERPROFILE%\.cargo\bin` 中的 rustup
shim；真实工具链选择、错误 448 的处理及构建后滚动更新见
[Windows 节点原生构建与滚动部署](deploy-windows.md)。

## Suites

For the runner command use `python3 tests/run_validation.py --only NAME --list`.
Add `--real-only` for real CLI suites. `--binary` defaults to `target/release/sessiondock` in the
runner. A suite using its own debug binary may also require `target/debug/sessiondock`.
Check `--help` before invoking a script directly.

Open the [suite directory](validation-suites.md) for coverage and direct script links.
For source-specific cases, see [SDK coverage](validation-suites.md#sdk-and-native-adapters)
and [additional scenarios](validation-suites.md#source-specific-checks). Some migration
cases require [a private SSH peer](#ssh-peer-migration).

## Adding a suite

`tests/run_validation.py` discovers suites after the fixed Rust checks:

1. Every `tests/*.py` with `if __name__ == "__main__"` and no
   `# run_validation: skip` marker in the first 40 lines becomes a suite, except `run_validation.py`.
   Shared helpers (`*_fixtures.py`, fake CLIs, `hub_fake_node.py`) carry the
   skip marker or have no main.
2. The runner detects `--browser` and `--binary`, adds `--native-binding` for the
   second `lifecycle_browser.py` entry, and fills supported artifact and host options.
   Inspect `--list` for the exact invocation.
3. For suites that invoke real CLIs, use a [real CLI suffix](#real-cli).

Name new suites `*_browser.py`. Print `PASS …` lines on success. Exit
non-zero on failure. Copy fixtures into temporary directories only; never write
into the repo, native homes, or production paths.

附属关系初始化、显式解除与迁移的回归范围见
[nesting-regression-audit.md](nesting-regression-audit.md)。

## Functional review entry

`python3 tests/run_functional_review.py --binary target/release/sessiondock
--output target/functional-review` runs the reviewed browser portfolio. Use
`--only suite_browser,...` to select scenarios and `--jobs 1` for timing runs.
It uses the invoking Python with Playwright, repository fixtures and
[`functional_operations.json`](../tests/functional_operations.json), with no
external inventory directory dependency. The catalog lists expected inputs and
results for all current operation IDs; it is not a claim of execution. The output
contains current suite status, per-operation scenario evidence and explicit
remaining scope. A passed shared scenario does not imply every state combination
passed. Run Rust build/format and document checks separately.

The runner invalidates its previous result before launching browsers and exits
nonzero on failure. Diagnostic suites use `browser_evidence_fixtures` to replace
old results with `running`, then `passed` or `failed`, retaining the exception in
`failure.txt`. `SESSIONDOCK_TEST_EXPECT_BROWSER_FAILURE=1` makes
`audit_delivery_browser` assert absent rendered text after a real session click;
this is a browser-driven negative check of runner exit/evidence behavior, not
an accepted product pass.

See [diagnostic scenarios](validation-suites.md#diagnostics-and-interaction-cases) and
[remaining UI operations](validation-suites.md#remaining-ui-operation-scenarios) for the individual checks.

## SSH peer migration

The default Chromium sweep includes [migration controls and legacy receipt recovery](../tests/session_clone_browser.py),
[shared-storage move refusal](../tests/session_bundle_browser.py) and [pending tasks and withdrawal](../tests/remaining_ui_tasks_browser.py).
The public dialog selects a destination and sessions, preserves native IDs, and submits a background job.

Use `--peer <SSH_ALIAS>` on a shared checkout with separate private temporary filesystems.
See the [peer suite list](validation-suites.md#direct-ssh-peer-runs) for scenarios.

[session_native_transfer.py](../tests/session_native_transfer.py) provides the fixed-ID browser move helper and an opt-in native CLI resume worker.

[Droid 跨机移动](../tests/droid_move_browser.py) runs explicitly with `--peer`, covering native session/settings/snapshot preservation and shared snapshot index merging through Chromium and an isolated SSH peer.

[Agy 跨机移动](../tests/session_selected_move_browser.py) 通过 `--agy-only --peer <测试节点>`
验证私有目录中的迁移、补偿、重试和回迁。两端安装 Agy 后，可显式运行
`python3 tests/agy_real_browser.py --binary target/debug/sessiondock --move-peer <测试节点>`
验证真实 CLI 续聊。两组测试均要求 SSH 对端共享测试工作区，使用彼此独立的临时目录。
真实 CLI 只访问本地模拟模型网关。
