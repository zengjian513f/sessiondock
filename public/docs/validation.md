# Browser validation

Build the core and install Python Playwright with Chromium:

```sh
cargo build --locked -p sessiondock -p ptyhost -p sdkhost
cargo build --release --locked -p sessiondock -p ptyhost -p sdkhost
python3 -m pip install playwright
python3 -m playwright install chromium
python3 tests/check_docs_links.py
python3 tests/check_agents_md.py
python3 tests/run_validation.py --list
python3 tests/run_validation.py --only legacy_browser,hub_browser
```

On Linux, Playwright may require system browser libraries (`playwright install
--with-deps chromium` installs them with the appropriate OS privileges). The
core application itself does not require privileged execution.

Use `--only` to select suites covering a change. Tests drive headless Chromium
against loopback servers and synthetic data in private temporary directories.
They do not require production session roots or a private fleet. Suites ending
in `_real` or `_real_browser` are opt-in, need the corresponding CLI installed and can spend credits;
the normal runner excludes them unless `--include-real` or `--real-only` is used.
When using either flag, add `--skip kiro_sdk_real_browser`. Run that suite
directly with its required isolated login, binary and model options
(`python3 tests/kiro_sdk_real_browser.py --help`).

`run_validation.py` also has Rust build/lint lanes. Its full cross-platform sweep
needs additional tools such as `cargo-xwin`; use the targeted browser commands
above for local feature validation. The source-tree brand checker requires a Git
checkout; in a plain exported directory, use browser and documentation checks
directly until you initialize the independent public repository.

## CI scope

`deploy/ci_plan.py` selects suites from changed files and helper imports. Docs-only
changes run checks without building the app; frontend jobs build only browser
prerequisites. Rust jobs check affected packages. Manual `full` requests complete
synthetic acceptance; real CLI suites remain opt-in.

## Included suites and utilities

The exporter appends the complete Python entry-point inventory below. This list
records available tools, not a claim that every suite was run for this release.
