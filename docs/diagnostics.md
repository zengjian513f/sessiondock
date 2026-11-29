# Browser diagnostics

`POST /api/audit/browser` accepts browser-side receipts when
`SESSIONDOCK_AUDIT_DIR` is configured. The directory is created as needed and
chmodded to `0700` on Unix. Files are
created with mode `0600`.

The wire shape is `{page_id|_page_id, uid, _build, _trace_id, events:[...]}`.
The route keeps the 4 MiB request-body limit and maximum of 100 events per
request. A malformed top-level body returns `400`; a larger body or event list
returns `413`. Non-object events and names outside
`[A-Za-z0-9_.:-]{1,160}` are skipped. Envelope fields are converted to text and
clipped to the database column limits.

The service stores structured metadata in daily
`browser-YYYY-MM-DD.jsonl` files. It does not retain the browser `content`
field. Diagnostic `data`: known credential keys are
replaced with `<redacted>`, recursion stops after depth 12, and paths, strings,
arrays, objects and serialized values have no additional Rust-only limits.

Writers use a nonblocking queue with the 20,000-item capacity. A full
queue remains best effort and returns `202` with `dropped:true`. There is no
per-client rate bucket, concurrent-parse gate, queued-byte cap, file-size
rotation threshold or retained-byte cap. The writer filters matching daily and numbered JSONL segments by server
`received_at` on startup and every 60 seconds, including while idle. Records
older than rolling 24 hours expire; mixed-age files retain recent records.
Cleanup lag is up to 60 seconds plus writer/IO time. Malformed, undated and
non-UTF8 rows in owned segments expire 24 hours after file modification;
readable recent rows in the same file survive. Rewrites preserve that mtime.
Owned `.jsonl.retention-tmp` crash files use the same age rule. Unknown files,
symlinks, directories and externally compressed files are not owned by this
writer and are untouched (it never creates compressed segments).
A metadata/earliest-expiry cache skips unchanged recent segments; known local
appends update the cache without reparsing their prefix. Health exposes
`retention_scanned_bytes` for maintenance measurement. Cleanup failures increment `write_errors`
and emit a rate-limited warning; they do not reject business operations.
Saved bug-report evidence and business/session files are outside this cleanup.

`GET /api/health` reports accepted, rejected, dropped, written and queued
counters. Shutdown closes admission and drains queued records within the
configured shutdown deadline.

## Hub diagnostics

Hub settings and terminal transport receipts use the same bounded dedicated
writer and shutdown drain, in `hub-YYYY-MM-DD[.NNNN].jsonl` segments. Startup
and idle cleanup retain rolling 24 hours using `received_at`, or legacy `ts`.
Settings changes carry page/trace IDs and operation duration alongside their
existing metadata. Sink initialization failure disables diagnostics with a
warning rather than preventing the Hub from serving business operations.
`tests/hub_diagnostics_browser.py` exercises settings writes and independently
checks registry persistence, correlation, mixed segments, idle cleanup and flush.

## Browser request cadence

Ordinary receipts are batched for up to 5 seconds, with up to 100 events and
48 KiB per HTTP batch. Reaching 100 queued events triggers an earlier flush;
error receipts bring the pending flush forward to 100 ms. New ordinary events
do not postpone the existing deadline. Failed requests wait at least 5 seconds
before retrying, including when new events fill the queue. Page hiding/unloading still flushes via
beacon, and long-frame beacons remain immediate. One fetch may be in flight,
with a 10-second timeout including the body. Pending events are bounded by
500 entries and 512 KiB; terminal summaries have 64 buckets. Diagnostic drops
never reject business input. `browser.audit.delivery` carries cumulative
network, non-2xx, timeout, beacon-refusal and capacity/drop counters. A failed
summary send does not reset those counters; a later successful batch reports
them. Beacon acceptance cannot prove server persistence and does not acknowledge
these statistics.

Rust pages omit the `content` body before sizing/queueing receipts: the intake
only persists structured metadata, so transferring DOM/message/terminal
snapshots would add bandwidth and fragment batches without retaining evidence.
The trace IDs, timestamps, status, latency and other `data` fields remain.
This batching does not slow input readiness checks or conversation updates.

## Whole-page stall recording

Every frontend HTML entry starts a dedicated worker when browser audit is enabled.
Once per second while the page is visible the worker asks for an event-loop reply
and an animation-frame reply. Five seconds without either yields one
`browser.watchdog.stalled` receipt, sent **by the worker while the page is still
unresponsive**. The next healthy interval yields `browser.watchdog.recovered`.
Join them by page ID and `data.incident`. Compare task and frame gaps and their
last reply times. A frame reply observes a callback before paint. A missed reply
alone cannot identify a lock or establish whether pixels reached the display.

The receipt carries the last observed surface, view, session and SDK item count
when available, and up to 16 recent metadata markers. These include input kind,
control ID and dispatch delay, request trace IDs, navigation and render stages,
and entry into SDK history or snapshot work. Typed keys, drafts, message bodies,
file paths and tool output are excluded from these markers. Correlate the UTC
times with existing long frames, HTTP, SSE and terminal receipts. The node keeps
the ordinary audit retention window. For a Hub page without a scoped session,
the worker uses the explicit node when available or an online node as its
audit destination. The page identity and surface remain in the receipt.

Healthy probes stay inside the browser. Hidden, sleeping and unloading pages
stop probing. A scheduling gap in the worker itself resets the observation
window. A closed tab, lost network or suspended renderer can prevent delivery.
For CPU stacks, input dispatch, layout, paint and GPU activity, start an Edge
DevTools **Performance** runtime recording before the stall with JavaScript
sampling enabled. Stop and save the trace after the affected interval. If the
whole renderer hangs permanently, collect the renderer’s native thread dump
while it is still hung to inspect lock owners and waiting threads.

## Main-thread long frames

The page reports every main-thread frame of 1 s or longer as
`browser.main_thread.long_frame` (severity `warning`), at most 60 per page
load. The browser's `long-animation-frame` entry supplies the attribution in
`data.scripts[]`: `invoker` (for example `WebSocket.onmessage`,
`TimerHandler:setInterval`, `EventSource.onmessage`), `invoker_type`,
`function`, `url` (relative to the page) and `char` (source position), plus
per-script `duration_ms`, `forced_layout_ms` and `pause_ms`. The frame itself
carries `duration_ms`, `blocking_ms`, `render_ms`, `style_layout_ms`,
`heap_mb` (`[used, total, limit]`, Chromium only), `dom_nodes`, the selected
view, visibility, the audit queue length and the terminal state.

`data.work[]` adds application-side synchronous phase timings for SDK history,
Codex snapshots/events/stream paints, other native SDK snapshots, conversation
mutation/resize observers and syntax-result application. Only phases taking at
least 50 ms are retained (the latest 64); a frame includes at most 16 overlapping
samples. Each records its phase, starting UID/view, elapsed time and relevant
counts, never message text. `start_ms` is relative to the frame start. Nested
phases overlap, so their durations must not be summed. A later frame does not
inherit earlier, unrelated samples. Both long frames and DOM snapshots include
SDK connection/item/history counts and separate live/history DOM counts.

An empty `scripts` array does not exclude application JavaScript: observer or
asynchronous work can lack useful browser attribution. The phase samples cover
only their instrumented synchronous calls, not all browser work. Missing samples
therefore do not prove a GPU, extension, network or browser-engine fault.

The record is sent with `sendBeacon` the moment the observer fires, not
through the batched queue: the browser process owns the request as soon as it
is queued, so the record survives even when the next frame never ends. A page
that freezes for good can retain earlier completed long frames, but an unfinished
frame cannot report its final duration or application phase. The page registers no
service worker for the same reason: a navigation to the same origin would wait
for a worker started inside the existing, possibly frozen, page process.

## Response bodies

Every audit post reads its response body to completion even though the page
only needs the status. An unread fetch response keeps its 2 MiB shared-memory
data pipe — one renderer file descriptor — until garbage collection; at one
post per second the renderer's 1024-fd soft limit fills within minutes, after
which the GPU command buffer cannot allocate shared memory and the tab freezes
in native code with no JavaScript on the stack. `tests/renderer_fd_browser.py`
guards it.

## Terminal opening and response phases

### Reproducible keyboard round trips

`python3 tests/terminal_rtt_browser.py --binary target/release/sessiondock`
opens the real console UI against a private raw-mode echo child, first through
the node and then through an authenticated test Hub. Chromium presses actual
keys; each reply has a sequence number. The suite checks every key returns
exactly once, reaches the grid, produces no page error, and leaves the synthetic
native record unchanged. Five warmup keys precede 40 individual keys and 40
keys in groups of eight. Timings are observations, not latency pass/fail limits.

`--output FILE` saves individual samples, browser/build information, phase
frame/byte/paint counts, and p50/p95/max for keydown → WebSocket send → matching
PTY reply → Canvas draw completion. Percentiles use nearest rank for p95.
The draw endpoint is **not compositor presentation or physical display latency**.
No clock synchronization between machines is needed: all timestamps come from
the same browser's `performance.now()`.

For a remote browser, `--serve FILE` keeps only the temporary loopback fixtures
alive and writes their URLs and synthetic UIDs. Forward those loopback ports
with SSH, then run the same script on the client with `--base URL --uid UID`.
Creating `FILE` with its suffix replaced by `.stop` shuts the fixtures down;
they also expire after 15 minutes. These options are for private fixtures,
never existing production sessions. `--ptyhost` and `--hub-binary` select saved
binaries independently; `SESSIONDOCK_TEST_WEB_DIR` selects saved frontend assets.

On 2026-10-09, Chromium on Cetus exercised an isolated shell on Lyra over an
SSH loopback forward on the existing network. The test Hub was colocated with
the node. Each cell below is the median **keydown-to-Canvas-draw** time in ms,
with 40 measured keys per phase. The first baseline preceded all experiments;
each experiment changed one candidate setting relative to the baseline setup.

| Trial | Node, individual | Node, grouped | Test Hub, individual | Test Hub, grouped |
| --- | ---: | ---: | ---: | ---: |
| Existing release binaries and frontend | 23.40 | 29.00 | 28.65 | 28.10 |
| Accept sockets with `TCP_NODELAY` | 23.65 | 27.65 | 27.25 | 29.00 |
| Draw synchronously instead of waiting for animation frame | 14.50 | 17.15 | 18.10 | 17.40 |
| Host grid quiet wait changed from 1 ms to zero | 24.05 | 26.75 | 26.05 | 28.70 |

Baseline node send-to-reply medians were 14.40/14.85 ms; reply-to-draw medians
were 8.40/14.10 ms for individual/grouped input. `TCP_NODELAY` and removing the
quiet wait did not establish a repeatable improvement in this setup. Drawing
synchronously advances the measured draw boundary, but this does not establish
earlier presentation and removes output coalescing. None of these experimental
runtime changes was retained.

Limits: this was a small synthetic-shell observation, not a measurement of the
production HTTPS proxy, the remote production Hub's upstream connection, or
Claude/Codex/Grok rendering. SSH forwarding changes TCP boundaries, so the
`TCP_NODELAY` result cannot rule out Nagle delays on the production node link.
The starting binaries were the existing release artifacts; experimental Rust
binaries were rebuilt from the current checkout, so unrelated intervening code
is another confounder. After the last browser run passed, Cetus SSH reset while
copying its result file and a planned fresh-build baseline repeat could not run.
The last Hub summary survived in the orchestration log; its raw samples were
not retrieved. These data neither identify the reported production slowdown
nor justify claiming a user-visible speedup.

### Claim and attach receipts

Browser `post()` receipts share `trace_id` and `page_id`:

- `browser.http.response.headers`: fetch returned response headers; records
  `status` and `headers_ms` from request start.
- `browser.http.response.received`: the body was read and JSON parsed; includes
  separate `headers_ms` and `body_ms` (body read only), plus total `duration_ms`.
- `browser.http.request.failed`: records `phase` (`headers`, `body`, or `parse`),
  nullable `status`/`headers_ms`, `timeout_ms`, visibility and online state.
  An online browser can still have an unreachable or stalled connection.
- `browser.http.transport.failed`: shares the request trace for history reads
  and draft reads/saves that time out or fail in the browser's fetch or body
  reader. `deadline_lateness_ms` measures how late the JavaScript timer ran.
  A uniquely matched Resource Timing entry adds the protocol and relative
  DNS, connection, TLS, request and response milestones that the browser
  made available. Missing or ambiguous entries are identified explicitly.
  These fields omit request URLs, contents and credentials. They describe
  browser-visible timing. TCP retransmission and its location require evidence
  from the transport endpoints.

The node records `terminal.claim.received` on entry to the decoded claim
handler and `terminal.claim.response_ready` when it returns, including errors.
These carry the browser's trace/page/build headers, the target UID/name,
status and elapsed milliseconds. They use the existing nonblocking audit writer
and appear in bug-report bundles. A missing response-ready event may mean a
pending/cancelled request or a dropped audit record; it does not prove a hang.
Response-ready proves handler completion, **not delivery to the browser**.
No lease token, request body, response body or terminal text is recorded.

Terminal receipts share `connection_id` and terminal name:
`browser.terminal.connecting` → `browser.terminal.first_output` → (grid only)
`browser.terminal.snapshot_applied` → `browser.terminal.first_paint`.
First-output is immediate, unlike the existing 750 ms aggregated byte counts.
The grid records its first complete snapshot after parsing/application, then
its first nonempty canvas render with a nonzero layout rectangle. Hidden
canvases wait until rendered while shown; incomplete JSON does not count as a
snapshot. Paint records include pane visibility, document visibility, dimensions
and elapsed time from connection creation. This measures a canvas draw, not
physical display/compositor presentation. The first malformed grid line is
reported as `browser.terminal.grid_parse_error` with its length, never its text.
These first-frame/error markers reset on a new attachment, not on every diff.

The node records its side of each attach with the page's `page_id` and, in
`data.connection`, the page's connection id. Frames are aggregated into windows
that close 1 s after their first frame:

- `terminal.input.written`: browser frames the node received and wrote to the
  host (`frames`, `bytes`, `span_ms`), with `max_write_ms` covering the
  per-name gate wait plus the host write acknowledgement.
- `terminal.output.sent`: host output handed to the browser socket, with
  `max_write_ms` for the slowest socket write.
- `terminal.attach.closed`: the close code and reason.

A `max_write_ms` of 1 s or more is a warning. Page `browser.terminal.input` rows
without a matching `terminal.input.written` window locate a gap between browser
input and a recorded host write; they do not prove that no frame reached the
node. The input receipt is emitted after the gated write, and cancellation can
drop an unfinished aggregation window; audit delivery is also best effort.
Prompt input receipts followed by no `terminal.output.sent` are consistent with
no CLI screen change. Output sent but not received points to the link back to
the browser. Only counts and timings are recorded, never terminal bytes.

`tests/terminal_diagnostics_browser.py` clicks the mobile console, sends shell
input, correlates node/browser claim and terminal I/O receipts, checks the
node's close receipt, and exercises real delayed HTTP
headers and bodies using isolated loopback fixtures.

### Locating a stalled terminal across the Hub

The browser, Hub and node now keep the same page and connection identifiers
through these additional metadata-only receipts. A successful write at any
boundary means that boundary accepted bytes, not that the CLI processed them.

| Receipt | What it establishes |
| --- | --- |
| `browser.terminal.input` | The console produced input; `transport` selects HTTP or WebSocket. |
| `browser.terminal.frame.sent` | WebSocket `send()` returned, with input/resize/ping kind, per-connection frame/byte totals and `buffered_bytes`. |
| `browser.terminal.frame.send_failed` | `send()` threw; records the exception name, not its message or payload. |
| `browser.terminal.heartbeat.pong` | Pong ID, whether it matched the pending probe, and matching round-trip time. Timeout records also include the pending ID and cumulative send counts. |
| `hub.terminal.transport` | Hub `browser_read`, `node_written`, `node_read`, `browser_written`: cumulative bytes/calls, pending duration, EOF and I/O error kind for each boundary. |
| `terminal.transport.progress` | Node decoded input received versus written to the host; ping/pong counts; current input/output stage and duration. |
| `browser.terminal.transport.dropped` / `.closed` | Browser-side disposal and actual close, including replaced sockets and their final send totals. |

Hub/node snapshots are emitted on opening, every five seconds (including quiet
connections; Hub periodic snapshots start after the upgrade), and on exit.
Node state lives outside the cancellable I/O futures,
so replacement, shutdown and an unfinished write retain the counters and stage.
Input stages distinguish `attaching_host`, `waiting_browser`, `waiting_gate`,
`writing_host` and `queueing_pong`; output stages distinguish readiness control,
waiting for host output and writing to the browser. Node snapshots include the
audit service's cumulative dropped-event and disk-write-error counters.

Hub byte counts include WebSocket framing; browser/node input-byte counts do
not. Compare the two ends of each Hub direction, not Hub raw bytes against
decoded PTY bytes. Response bytes prefetched with the HTTP upgrade are included
in `node_read`. No WebSocket payload parsing, input replay or protocol change is
introduced by these meters.

With Hub audit enabled, the original snapshot is stored in its private
`hub-YYYY-MM-DD.jsonl`. An independent bounded diagnostic queue also forwards
it to the node's existing audit intake. There it is named
`browser.hub.terminal.transport` because that intake prefixes event names;
`data.observer: "hub"`, `observed_at`, page/connection and node ID establish its
origin. These copies therefore enter ordinary `events.jsonl` bug bundles,
including remote captures, without depending on the browser to relay them.
Forwarding failure or queue overflow is recorded locally as
`hub.terminal.audit_forward_failed` / `.audit_forward_dropped`; it never blocks
terminal traffic. If the node was unreachable, inspect the Hub's local file.
Logs are still best effort; an absent receipt alone is not proof of lost input.

For example: browser send counts increasing while Hub `browser_read` stays
unchanged places the gap before Hub receipt; Hub read increasing with node-write
stalled places it in Hub upstream forwarding; node decoded receive increasing
without host writes places it in the node stage recorded alongside those counts.
A node pong count increasing without a matching browser pong places the gap on
the return path. The two Hub return counters further split that path.

`tests/terminal_heartbeat_browser.py` exercises both direct node and real
authenticated Hub paths in Chromium. It blocks each direction separately and
also blocks the very first upstream heartbeat/input while the initial screen
still arrives. Assertions join all three layers, retain final state on
replacement, verify uncertain input is not replayed, and check that terminal
text and node credentials do not appear in these logs.

## Embedded information and resource views

`dom.snapshot` (also used by bug reports) records `view` separately from the
terminal connection/mode. `terminal.visible` uses rendered geometry and CSS;
an open WebSocket may remain connected while the information/resource view
hides the terminal. `content_view` contains the pane and scrolling element's
client/scroll dimensions, positions, display and overflow. Information views
also include the iframe document's root and body measurements.

`content_view.changed` records open/close, and `content_view.loaded` records
document load, successful content load and failures. Resource polling records
state transitions, not repeated successes. Explicit refreshes retain receipts.
Passive wheel observers in the iframe document and resource pane aggregate
attempt counts/deltas and before/after layout for a fixed one-second window
into `content_view.scroll`. `moved` also detects movement that returned to its
starting position. No movement alone is not an error: compare direction,
position, dimensions and overflow to distinguish an edge from blocked scrolling.
Leaving a view flushes its pending window and removes its listeners. These
metadata-only events use the existing bounded 500-event browser queue and
batched intake; no text, input values or credentials are collected.

An intentionally modal-covered console button records `occluded_by_modal` in
its normal state receipt, rather than a `console.button.missing` error.
Missing, hidden or clipped buttons remain faults.

## Queued-input observations

`dom.snapshot` and `browser-state.json` include `cli`: last observation time,
instance/input state, queued request IDs with state/send/enqueue times, and the
rendered bubbles' IDs, states, visibility and dismiss-button presence. Queue
renders also schedule a snapshot. No input/editor text or new digest is logged.
Reports additionally freeze the origin node's read-only receipt metadata in
`manifest.session.cli_diagnostics`, including receipts older than the 15-minute
audit window and receipts recovered after a service restart. Remote capture
carries this with the session row. Capture does not observe, reconcile, dismiss
or resend input; null observation fields mean no in-memory observation exists.

## Process-owned runtime diagnostics

The node, detached PTY hosts and resource collector share the metadata writer in
[`crates/runtime_log.rs`](../crates/runtime_log.rs). This extends ordinary runtime
logging; browser/audit and Hub audit retention are unchanged.

| Process | Default sink and correlation |
| --- | --- |
| Node | `SESSIONDOCK_STATE_DIR/runtime-logs`; HTTP keeps page/trace, method, path without query, status and duration. Without a state directory, stderr remains caller-owned. `SESSIONDOCK_RUNTIME_LOG_DIR` explicitly selects a private directory; `-` selects external stderr. |
| PTY host | `<explicit --dir>/runtime-logs`, opened by the host itself; name, instance ID, optional UID, PID, attachment client ID and elapsed time. No service-owned pipe, stdout or local wire change. |
| resource-agent | `--state` with extension replaced by `runtime-logs`; node ID, PID, local request sequence, operation, duration and error kind. Collector diagnostics retain byte/loss counts only, never raw stderr. `RESOURCE_AGENT_BPFTRACE` can select an administrator-provided collector executable (default `/usr/bin/bpftrace`); browser tests use a local fake emitting no kernel observations. |
| Hub runtime / external proxy / old journal | Existing stderr or external configuration. Shared journal cannot safely be expired by project; no global vacuum or proxy policy change is made. Hub audit has its separate existing writer. |

Records include UTC `ts` and receipt `timestamp_ms`. Host open/close, startup/exit,
output delivery failure and screen reset are recorded; successful terminal
frames are not. Resource startup/exit, collector ready/failure, probe outcome,
slow/error local requests and persistence failures are recorded. Successful
resource polling produces no event. Local resource request IDs do not claim to
be browser trace IDs: correlate via node, operation and time. The PTY wire is
unchanged; host client IDs are local, joined to node attachment diagnostics by
host identity and time, not a fabricated end-to-end connection ID.

Admission is nonblocking, bounded by 1,024 queued items and 8 MiB plus one
in-flight item. A worker retains at most 128 aggregation keys. Diagnostic records over 16 KiB
are counted as dropped; business inputs are unaffected. The first event
is delivered immediately; repeats of the same level/event/code/status/path/source
are summarized after five seconds, with `repeat_count` (additional events), first
receipt time/trace, last receipt fields and elapsed time. Correlation IDs do not
defeat aggregation. Dropped records, failed writes, cleanup errors and all
warning/error event counts remain cumulative, including failures while the sink
is unavailable. `log.delivery` retries changed totals at most once per minute;
failed summary writes never acknowledge totals. Node health and collector health
also expose counters. Shutdown drains normal work for at most one second;
a stuck filesystem or external stderr thread cannot hold host/service exit.
A process killed without graceful shutdown cannot flush pending diagnostics.

Only `runtime-<pid>-<minute>.jsonl` files in these dedicated directories are
owned. Each write reopens the current minute segment, so rotation cannot strand
logging on an unlinked descriptor. Maintenance runs at startup and every
60 seconds on the worker, including idle periods; the node also maintains its
configured host directory for exited PIDs. On Unix, live PIDs are left to their
own host; each host parses only its own PID shard. A persistent
`.runtime-maintenance.lock` serializes same-directory sweeps with a nonblocking
OS lock; contention defers one sweep, never blocks the PTY. Directory enumeration
still occurs per process, but retained bytes are not parsed once per host.
Active minute segments are
skipped. Valid records expire by receipt time after 24 hours. Mixed files retain
recent records byte-for-byte; malformed, invalid-UTF8 and partial bytes use the
file mtime plus 24 hours. A read-only first pass checks expiry; files with no expired records create no
scratch file and write no retained bytes, including after restart. Mixed files
use a second streaming pass only when pruning is necessary. Scanned-byte
counters include both passes. Rewrites preserve mtime. Strictly named orphan cleanup
temporaries expire by mtime. New scratch names include PID, time and a process
sequence, retry existing names and have an RAII cleanup guard on every exit.
Recent crash leftovers are preserved without blocking later sweeps. If the
filesystem prevents even scratch removal, that failure is counted and the
leftover expires after 24 hours once maintenance can write again. Cache entries use size/mtime/earliest expiry, bounded
to 4,096 files; changed or expired segments are reread, and restart rebuilds the
cache. Filesystem failure can extend retention; counters expose this condition.
Normal cleanup lag is up to one minute plus the background sweep duration.

The writer does not compress logs. Externally compressed/renamed files are not
owned merely because they resemble logs, and are not silently deleted. No
session/native records, resource attribution/usage ledgers, final screens,
saved bug reports or shared system journals are cleanup targets. Existing
external journal/access archives retain their external policy. Already-running
PTY binaries keep their old logging behavior until their sessions naturally end;
deploying the new binary does not restart those hosts.

[`tests/runtime_layers_browser.py`](../tests/runtime_layers_browser.py) creates a
fake CLI through the real page, sends input, opens/refreshes resource views,
restarts only the private web service and reconnects to the same host. It checks
independent log/persistence fixtures, rotation, mixed/corrupt records, actual
idle maintenance, cleanup/sink failure, recovery and default/detailed request
volume and response timings. External stderr failure, full-pipe saturation,
cumulative-summary retry and bounded shutdown additionally use the existing
[`runtime_log_fault_browser.py`](../tests/runtime_log_fault_browser.py).

[`tests/runtime_final_review_browser.py`](../tests/runtime_final_review_browser.py)
creates multiple hosts through Chromium, measures per-host scan bytes, injects
atomic replacement/removal failure, verifies recovery and protected fixtures,
and reconnects after node restart before checking exited-host maintenance.

特定事故的调查经过见[历史事故与验收记录](history-incidents.md)。

## Fulltext search receipts

`browser.search.started`, `headers`, `progress`, `completed` and `cancelled` share
a trace ID with the HTTP request. Progress is sampled every five seconds; completion
records elapsed time, returned and visible counts, truncation and partial status.
Only query length and options are logged, never the query or result text.
