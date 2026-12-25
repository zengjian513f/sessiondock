# Installation and local setup

Run these commands from the repository root with a Rust 2024 toolchain:

```sh
cargo build --release --locked -p sessiondock -p ptyhost
env -i PATH="$PATH" SESSIONDOCK_WEB_DIR=web ./target/release/sessiondock
```

The service listens on `127.0.0.1:8741`. The frontend is served directly from
`web/`, relative to the working directory. It is snapshotted at startup, so
restart the service after changing its assets. Node.js is not required.

## Try synthetic sessions

The checked-in fixtures are synthetic. They do not start a CLI:

```sh
env -i PATH="$PATH" SESSIONDOCK_CODEX_APP_SERVER=off SESSIONDOCK_NATIVE_SDKS=off \
  SESSIONDOCK_CLAUDE_ROOT=crates/sessiondock/tests/fixtures/claude \
  SESSIONDOCK_CODEX_ROOT=crates/sessiondock/tests/fixtures/codex \
  SESSIONDOCK_GROK_ROOT=crates/sessiondock/tests/fixtures/grok \
  ./target/release/sessiondock
```

Copy fixtures to a private temporary directory before exercising writes.

## Select session roots

The POSIX examples above clear inherited configuration. For your own sessions,
set native roots in the service environment. SessionDock does not read `.env`.
Keep data and local settings out of Git. Run `sessiondock --check-config`
to validate configuration without starting a listener or CLI.

When `HOME` is set and the Claude, Codex, Grok, OpenCode and Agy roots are
all unset or at least one is under `HOME`, the node derives these defaults.
Set a variable to an empty string to disable that source, or set a specific
directory to override its default.

| Variable | Default under `HOME` |
| --- | --- |
| `SESSIONDOCK_KIRO_ROOT` | `.kiro/sessions` (also needs private projection storage) |
| `SESSIONDOCK_CODEBUDDY_ROOT` | `.codebuddy/projects` |
| `SESSIONDOCK_DROID_ROOT` | `.factory/sessions` |
| `SESSIONDOCK_OMP_ROOT` | `.omp/agent/sessions` |

## SDK host

For SDK sessions, run `cargo build --release --locked -p sdkhost` from
the matching source revision. The node checks `SESSIONDOCK_SDKHOST_BIN`,
then `SDKHOST`, then `sdkhost` (`sdkhost.exe` on Windows) beside the node
executable. The prebuilt core package requires a separate host installation
for SDK use.

## State and terminals

`SESSIONDOCK_STATE_DIR` enables persistent SessionDock metadata. Create the private
directory before launch. For terminal hosting, also configure an existing
private `SESSIONDOCK_PTYHOST_DIR` and provide lifecycle storage and
a launcher configuration when enabling create/resume/stop operations. The source
configuration contract is `crates/sessiondock/src/config.rs`; example launcher
fixtures live in `tests/lifecycle_fixtures.py`.

Stopping SessionDock does not kill its independent terminal hosts. Inspect or
manage a host only with `ptyhost --dir <explicit-private-directory> ...`.

## Serve other devices

Keep the ordinary listener on loopback and place it behind an authenticated
reverse proxy. Configure `SESSIONDOCK_PUBLIC_HOSTS` for the accepted browser
hosts. Proxy routing can use a prefix such as `/sessiondock/`. Host and origin
checks are not user authentication; the proxy must enforce access control and
support WebSocket upgrades and SSE streaming.

The optional Hub is the `sessiondock-hub` binary in the same package. Use its
`--help` for registration and startup commands. Nodes use a dedicated authenticated
listener: `SESSIONDOCK_NODE_BIND`, `SESSIONDOCK_NODE_TOKEN_FILE`,
`SESSIONDOCK_NODE_ID_FILE` and `SESSIONDOCK_NODE_PEERS` form the node network
configuration. Keep tokens outside Git, and only permit trusted peers. An ID file
alone can provide stable local identity without enabling a Hub listener.

External services and resource collection remain separate configuration choices;
see [integrations](integrations.md).
