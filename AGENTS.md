# SessionDock workspace

## Scope and boundaries

- Independent repository; follow current contracts in `docs/` (`TODO.md` tracks unfinished work; do not treat archived migration history as current guidance).
- The predecessor is not a compatibility surface: no code, tests, config, static assets, or frozen source references may carry its identifiers or branding (`tests/brand_names_check.py`). Historical Markdown and recorded benchmark queries retain original wording with explicit historical context.
- Production runs as user unit `sessiondock.service` under `/srv/sessiondock` behind the authenticated `/sessiondock/` proxy (private writable dirs). Ordinary releases preserve proxy routing; retirement maintenance requires an explicit request (`docs/replacement-checklist.md`).
- Native session files follow a **minimum-change rule**: ordinary reads never modify CLI roots; explicitly confirmed clone, move, and trash operations may patch only required identity, path, and dependent offset bytes, preserving all other bytes (whitespace, line endings, key order, escape spelling) — never reserialize entire records or insert missing fields.
- Tests use synthetic data, fake CLIs, loopback listeners, and private temporary runtime directories. Never run smoke tests against deployed service directories or production sessions. Imported `ptyhost` keeps its original default directory: always pass an explicit `--dir`.
- Real-CLI browser suites (`*_real`) run only with `--include-real`, `--real-only` (`docs/release.md`), or direct invocation. Use Claude `claude-haiku-5-5`, Codex `gpt-6-luna`, or Grok `grok-4.7` at `low` effort via CLI args, assert the actual model, and use temporary homes — never change everyday defaults or fall back to costlier models (`/lyra-share/agent-rules/references/cli-model-isolation.md`).
- Never commit deployment addresses, personal absolute paths, credentials, runtime data, build outputs, or local environment files. Hub SSH and node addresses live in untracked `deploy/targets.local.json`; verify target identity before remote operations.

## Delivery and deployment

- `origin` is `zengjian513f/sessiondock`. Validate, commit, and push completed changes without extra confirmation; deploy runtime changes per the scope rules below. Stage only this task's changes and preserve concurrent edits.
- Match validation and artifacts to what changed (mixed changes take the union of affected scopes, not an automatic full release):
  - **Frontend-only**: run affected Chromium suites + visual checks, then deploy with `--web-only --targets <all-affected-node-and-hub-targets>` (exclude resource-agent targets; do not rebuild backend/ptyhost or restart unrelated components).
  - **Docs/rules-only**: run `python3 tests/check_docs_links.py` and `python3 tests/check_agents_md.py`, commit and push; no build/deploy/restart.
  - **Test-only / deploy-script-only**: validate affected scope (deploy-script changes also exercise planning/CLI via temp inputs or `--dry-run`); do not publish unchanged runtime artifacts.
  - **Backend / resource-agent / service units**: build, validate, and deploy affected artifacts to every instance of that component (add `--with-ptyhost` only when ptyhost is affected; standalone `push` requires explicit `--stage`).
- **Target coverage is separate from artifact scoping**: inventory every enabled target in `deploy/targets.local.json` and include every instance of each affected component (shared frontend/session behavior covers all SessionDock nodes AND the Hub). Never sample machines by bug-report host or convenience; state the complete target set and exclusion reasons before deploying.
- Use `python3 deploy/deploy.py deploy` (`--dry-run` to inspect, `--test-suites` for scoped checks, `--test full` when explicit, `--test none` only with recorded completed checks, `--all` only when every target is affected) and `deploy/fleet_status.py` for read-only fleet status; do not hand-roll scp/restart sequences. Deploy committed `HEAD` unless the user specifies another source (`--allow-dirty PATH` for explicit extras).
- Attempt every in-scope target (including targets marked unreachable by preliminary checks); skip repeat restarts for targets already verified healthy on identical artifacts. Report each target as deployed-and-healthy, already-current, offline, failed, disabled, or excluded-with-reason. After all in-scope targets are attempted, offline/failed targets may remain explicitly pending without blocking completion, provided fallback thresholds are met: at least one SessionDock node AND the Hub healthy for shared releases (or one healthy instance for component-only releases). Do not keep polling offline targets. See `docs/deployment.md`.

## Shared development checkout

- Lyra, cygnus, and pavo share this checkout. Run Cargo builds on lyra (`~/.cargo/bin/cargo` in non-login SSH) so Rust build artifacts stay unified (cygnus has `~/.cargo/bin/cargo` outside default non-login PATH, but keep shared checkout builds on lyra).
- Lyra holds GitHub credentials for `git push`; local `git commit` works on any machine with Git identity configured.
- Run Playwright Chromium validation where installed (cygnus; lyra only in Conda `p311`, used for Grok and Agy real-CLI suites). Record which checks actually ran; `--test none` is not itself validation.

## Visual consistency

- 所有界面修改遵循 `/lyra-share/agent-rules/references/web-ui.md`：实际操作最终页面并亲自核对截图，覆盖所有受影响来源、入口与组合状态（浏览器断言或委派审查不能代替执行者视觉验收）。
- 开发范围核对与证据记录见 [开发手册](docs/runbook-dev.md)；SDK 共同行为见 [SDK 界面合同](docs/sdk-ui.md)。不以历史修复或过期方案作为当前设计依据。

## Structure

- `crates/sessiondock`: Rust HTTP service; keep transport handlers separate from session/domain logic and ptyhost client code.
- `crates/ptyhost`: imported independent session host; preserve local wire protocol and process lifetime unless explicitly changed.
- `crates/ptyhost-client`: explicit-directory local protocol library; must not launch processes, auto-clean unknown host records, or expose host credentials.
- `web/`: production frontend at `/sessiondock/` (based on predecessor Python frontend `e5b023a`). Do not replace or delete `web/` without explicit user instruction. Keep changes small and capability-gated; missing row fields degrade like Python; preferences use `SessionDockCapabilities.stored` and `sessiondock.*` keys only.
- `reference/legacy-web`: frozen migration reference, not served or bundled; record intentional baseline changes in `reference/README.md`.

## Delegation

- Grok may draft one self-contained script, fixture, or document; review and record `grok-4.7 headless 产出，人工审阅` (with actual model). Never delegate delivery, authorization, native semantics, or ptyhost protocol (`docs/delegation.md`). Isolated worktrees are only for delegated packages, never ordinary fixes/deployments.

## Validation

- Behavioral authority: **match the frozen Python behavioral baseline**. The replacement is complete — do not add Rust-only input, path, size, depth, capacity, format, or queue rejection rules (nor override switches for removed rules). Preserve actual Python/host protocol limits, authentication, reference grants, and OS errors; every intentional difference must be a documented DELTA in the affected contract. Keep history, list, and search semantics aligned; pagination must not move live checkpoints.
- Validate every feature or bug fix through headless Chromium (`*_browser.py`) exercising real user interactions (click, type, submit, page navigation; a static render screenshot is insufficient). Do not add unit tests or non-browser suites; extend a browser suite instead (shared helpers in `tests/*_fixtures.py`).
- Select checks from changed behavior and dependencies, reusing compatible existing test binaries for frontend-only checks. Full sweep (`python3 tests/run_validation.py`) is for explicit release acceptance or cross-cutting changes; use `--list`, `--dry-run`, `--tags`, or `--only` (`docs/validation.md`).
- History read-model/pagination changes run `tests/history_browser.py` and `tests/history_pages_browser.py`; add `rich_tools_browser.py`, `grok_metadata_browser.py`, or `codex_names_browser.py` only when affected.
