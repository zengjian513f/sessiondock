# Release package and CI

## Linux package

```sh
python3 deploy/release.py [--ref REF] [--out DIR] [--check]
```

`deploy/release.py` builds one commit into
`target/release-packages/sessiondock-<version>-<short>-linux-<arch>.tar.gz`. It never builds the working tree: the commit is
extracted with `git archive` into a fresh temporary directory and compiled
there with `cargo build --release --locked`.

The archive holds one top-level directory with:

| Path | Content |
| --- | --- |
| `bin/` | `sessiondock`, `sessiondock-hub`, `sessiondock-transfer`, `ptyhost` |
| `web/` | `web/` as committed (served by `SESSIONDOCK_WEB_DIR`) |
| `README.md` | prebuilt-binary startup and configuration guide |
| `manifest.json` | commit, version, target triple, `rustc -V`, `source_date_epoch`, binaries |
| `web/release-version.txt`, `bin/<name>.version` | Source commit date (`source_date_epoch`); no content checksums |

`resource-agent` and `sdkhost` are not included. Resource collection uses a
separate Linux service whose build compiles an embedded BPF object with clang.
Stateful native SDK operation requires a separately installed [SDK host](sdkhost.md).

Reproducibility: build paths are removed with `--remap-path-prefix` (source,
Cargo home, work directory), `SOURCE_DATE_EPOCH` is the commit time,
incremental compilation is off, and the archive is written with sorted
entries, owner `0:0`, fixed modes (`0755` for binaries and directories,
`0644` otherwise), every mtime set to the commit time and a gzip header with
the same time and no file name. The same commit built with the same toolchain
(recorded in `manifest.json`) gives the same bytes. `--check` builds twice in
two different directories and exits 1 when the packages differ, keeping the
second as `<name>.second.tar.gz`.

Fleet deployment does not use this package; it keeps using
`deploy/deploy.py` ([deployment](deployment.md)).

## Release acceptance

This section applies to an explicitly requested versioned release, not ordinary
fixes or documentation changes; those follow the scoped workflow in
[AGENTS.md](../AGENTS.md#scope-and-boundaries).

Before tagging `v*`, on a development node with Playwright and the CLIs logged
in (cygnus has Claude and Codex; lyra has Grok and Agy, with Playwright in its
`p311` Conda environment):

1. Commit only the release's reviewed changes, preserving concurrent edits,
   and run the full sweep: `python3 tests/run_validation.py`
   (the Cargo lanes on lyra).
2. Run the paid real-CLI suites once:
   `python3 tests/run_validation.py --real-only --browser-jobs 1`. They use the
   cheap models from `AGENTS.md` at low effort with temporary homes, choose
   low effort in the page as a user would, and assert the model and effort the
   CLI actually recorded.
3. Record each suite as passed, failed, or not run with the reason (for
   example a provider usage limit) in the tag message. A suite that could not
   run is not a pass.
4. Push the tag; CI builds the package ([CI](#ci)).

The suites are kept out of the routine sweep and out of CI: they spend real
credits and need the operator's CLI logins.

| Suite | CLI | Covers |
| --- | --- | --- |
| `prompt_claude_real` | Claude (`claude-haiku-5-5`) | AskUserQuestion card pushed to the page, answered in the browser, answer in the native record, card cleared |
| `send_codex_startup_browser_real` | Codex (`gpt-6-luna`) | cold-start SEND from a new session: one exact native user message and a reply |
| `bug_report_codex_browser_real` | Codex (`gpt-6-luna`) | report dialog, native rename and the worker's first task |
| `send_grok_browser_real` | Grok Unified (`grok-4.7`, low) | catalog listed without a native model cache, model and effort chosen in the picker, one composer SEND, one native user query and a reply |
| `agy_real_browser` | Agy, loopback synthetic gateway | models/argv, composer, native binding and history, menu guards, stopped-session continuation |
| `agy_interactions_real_browser` | Agy, loopback synthetic gateway | native approvals, questions, write-in answers and menu commands |
| `agy_tools_real_browser` | Agy, loopback synthetic gateway | native `view_file` text and PNG results opened in Chromium |

The Agy suites run the installed real CLI against a local synthetic model, so
they need no login and spend no credits; they still need the CLI installed.
A suite on a machine without its CLI fails rather than skipping.

## CI

Both private and public workflows use `deploy/ci_plan.py` and the deployment
suite mappings. The plan is saved as a CI artifact and consumed by later jobs.

| Change | CI work |
| --- | --- |
| Docs/rules/tooling only | Documentation, source checks and deployment syntax/template checks; no Rust/browser job |
| Frontend | Affected browser suites; build only their missing test prerequisites, no Rust matrix job |
| Rust | Relevant package fmt/clippy on Linux; native Windows/macOS checks when platform paths change |
| Version tag or explicit `full` | Full synthetic acceptance and platform matrix; paid real CLIs remain opt-in |

The optional collector is selected when its source changes or the manual
`collector` input requests it. `v*` tags additionally build the reproducible
Linux release package after validation. Browser results/logs are retained for
14 days. Hosted checks do not claim validation on the user's production machines.

## Separate optional collector package

`python3 deploy/release.py --component resource-agent --ref HEAD` builds only the
Linux collector and packages its binary, service templates and installation guide.
The default core package does not build the collector. Packaging requires Python
3.11 or newer. Package README files describe the prebuilt binaries, with offline
public integration/collector guides; they do not copy the private repository README.
See [public snapshots](public-release.md) for a history-free source export and
[resource-agent](resource-agent.md) for the optional BPF build dependencies.
