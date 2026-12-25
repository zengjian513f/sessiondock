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

Use this procedure for an explicitly requested versioned release. For ordinary changes
follow [scoped validation and delivery](../AGENTS.md#delivery-and-deployment).

1. Select the reviewed commit and run the full synthetic sweep with `python3 tests/run_validation.py`.
   Follow the [shared checkout rules](../AGENTS.md#shared-development-checkout) for Cargo and Chromium.
2. List the real-CLI suites for that checkout with `python3 tests/run_validation.py --real-only --list`.
   Check each suite's platform, CLI, authentication and model requirements. Some use a synthetic
   gateway, others can spend credits. Follow the [isolation rules](validation.md#prerequisites).
3. Run `python3 tests/run_validation.py --real-only --skip kiro_sdk_real_browser --browser-jobs 1`.
   Use `--only NAME[,NAME…]` to split work across machines. Run the
   [Kiro suite separately](validation.md#real-cli) with its required arguments.
   Record passed, failed and unrun suites separately, with reasons for missing coverage.
4. For an authorized release, include the results in the tag message. Pushing the `v*` tag
   triggers [CI](#ci).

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
