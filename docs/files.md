# Files and FileDock

Directory browsing and file-manager operations are optionally provided by the independent **FileDock** service. Set `SESSIONDOCK_FILEDOCK_URL` on the node or Hub serving the page; unset disables the external integration. Its entry points use `?node=ID&path=ABS` at that configured base. Both files and directories use this entry. A file is
identified by its machine and absolute path; URL-encode query values.

`SESSIONDOCK_FILE_ROOTS` and `SESSIONDOCK_FILE_WRITE_ROOTS` are compatibility
settings. They do not define file access boundaries. Terminal operation or a
nonempty write-root list enables the node's file write service. See
[the file service setup](../crates/sessiondock/src/lib.rs) and [security model](security-model.md).

SessionDock's `file.html` and `files.html` are entry adapters. They derive the node
from the selected session's qualified UID (or `/api/meta` for a local node), resolve
a relative conversation reference through `POST /api/session/resolve-files`, and
navigate to FileDock. An explicit `node` and absolute `path` need no conversation
lookup. Failed resolution stays on the adapter page with the actual error and a
refresh action. The destination contains only `node` and `path`.

For a local HTML link such as `./album.html#section/twin`, the file reference
names the HTML document. Its fragment selects the initial view in FileDock.
For Codex text previews, `preview_end` on a file or resolution request identifies
the end of the original preview range. The node re-reads that range on the
selected main rollout and derives references from its projected text. A position
does not grant access. Links without a hint can reuse up to 16 recent preview ranges for
explicit paths before normal resolution. Ordinary history and subagent references
still use the selected view.

A referenced bare filename resolves against the selected session's cwd first,
even when history mentions a same-named file in another project. If that path
does not exist (or cwd is unavailable), resolution falls back to recorded paths
and immediate children of recorded directories. Multiple distinct fallback
targets remain ambiguous and require an explicit path; directories are not
searched recursively. Filesystem permission and access errors are preserved.

`capabilities.file_browser` and `filedock_url` advertise the configured integration
in `/api/meta` and the HTML capability declaration, including both adapter pages.
Prefer a same-origin authenticated reverse proxy. FileDock has its own binary,
private state, node tokens and deployment lifecycle. Its node mapping must use
the same stable identity as SessionDock; standalone nodes may configure only
`SESSIONDOCK_NODE_ID_FILE`, without a Hub listener.

With FileDock configured, the session title bar's directory (inline or in the
⋯ menu) is a link that opens `files.html?uid=UID&path=CWD` in a new tab; the
adapter derives the node and navigates to FileDock at that machine and cwd.
This also applies to launch-only sessions before native history exists or a
binding is confirmed: their receipt supplies cwd and the pending UID supplies
the machine. Both header paths reuse the same directory component.
Without FileDock the directory is plain text, not a link.

DELTA: without FileDock, conversation file links retain built-in text/media
previews and downloads via the existing single-file API. Direct path links and
directories explain that directory browsing is not configured and offer copying
the resolved path. They never navigate to an assumed external service.
Audio previews use the viewer's native audio controls with the checked file URL;
the file response retains its sandbox policy.

Conversation-specific responsibilities remain here:

- Recognizing file references in message/tool content, resolving relative paths
  against the selected cwd, and disambiguating names.
- Inline conversation media and its checked file responses.
- Agy typed non-image `native_files` references, including JSON and audio, use
  the same selected-session resolution, previews and downloads without changing
  message text. See [Agy attachments](agy.md#历史投影与证据).
- Uploading/recording conversation and bug-report attachments, and the
  console file paste that publishes straight into `sessiondock_attachments`
  ([terminal-input.md](terminal-input.md#console-file-paste)).
- Serving one referenced file (`GET /api/session/file`: raw, `mode=info`,
  `mode=preview`, `download=1`) for the conversation's own links.

DELTA (BUG-20261020-032856-824de4): user-message lines produced by SEND,
`附件N: ./sessiondock_attachments/<batch>/<file>` (including Windows separators),
render image previews and file links in ordinary chat and SDK views.
Reference resolution keeps the complete attachment path, including filename spaces.
Live items use the existing checked single-file API; history reuses projected
media without a second copy. If an SDK item precedes its native record/mirror,
the preview retries reference resolution until that record grants access.
Unchanged SDK snapshots preserve the preview DOM.
Numbered captions, file navigation and downloads remain available after reload.
Fenced examples remain literal; native input
and published files retain the existing textual-path contract.
Covered by [Codex compose](../tests/codex_sdk_compose_browser.py) on node/Hub and
[native SDK attachment display](../tests/sdk_attachment_display_browser.py).

DELTA: FileDock owns directory listing, file-manager actions and chunked uploads.
SessionDock exposes session-reference reads and multipart attachment publication.
It does not load or persist the retired directory-browser grant store; file reads
resolve references from the currently selected session.

DELTA (BUG-20261110-164720-cc1f8f): published composer attachments also count as references in that session’s main
view before native consumption, using only the server publication ledger. Draft
paths, unpublished uploads and another session’s attachments do not grant reads.

Conversation links recognize absolute Windows drive paths (`X:\project\file.md`
and `X:/project`) in code spans, Markdown links and parenthesized prose. Drive
letters are file references rather than URL schemes. Resolution remains scoped
to the selected session and happens on its node; copying a file's parent preserves
the drive-root separator (`X:\` or `X:/`).
原生回复中的 `file://` 文档链接同样通过所选会话、所属节点的引用解析和文件接口
打开，不交给浏览器访问本机文件。Markdown 标签保持原样，编码的空格与中文路径
正常解码；文件必须仍有该会话的原生引用证据。
文件引用不设应用层字符长度上限，路径是否可访问由节点操作系统决定；
百分号编码后的 URI 长度不作为文件路径长度。

Web addresses beginning with `http://`, `https://` or `www.` are clickable in
ordinary prose, including bold and italic text. Emphasis markers and trailing
prose punctuation remain outside the destination. Markdown links retain their
labels, and fenced code remains literal. File references in ordinary prose
still require parentheses, code spans or explicit Markdown links.

DELTA (BUG-20261118-100229-92fa67) applies to inferred POSIX paths in
parentheses and code spans. The first component must start with an ASCII
letter and may continue with ASCII letters, digits, `.`, `_`, `+` or `-`.
Later components can include non-ASCII characters. Explicit Markdown targets,
file URIs and typed attachments can reference paths under other roots.

FileDock does not load session history, establish conversation grants, or attach
uploads to a conversation. Its filesystem worker retains checked handles, OS
permission checks, bounded previews and streaming. Directory and file-manager
UI preferences belong to FileDock.

Validation: `python3 tests/files_browser.py` exercises actual conversation links,
node/path routing, unresolved-reference errors and direct directory entry on
desktop/mobile. `tests/agy_media_browser.py` covers inferred path links and
typed attachments in chat and SDK history on the node and Hub.
`tests/autobind_browser.py` clicks the launch-only directory
before the fake CLI writes its first native record, in wide/narrow light/dark
views (regression BUG-20261015-153941-18a613). FileDock's own browser and
node/hub suites validate previews,
downloads and mutations against synthetic files.

DELTA (BUG-20261013-223056-f48de9): configured FileDock previews CSV as a table
with a source toggle, reusing its document table styles. CSV parsing and bounded
preview handling belong to FileDock; SessionDock continues to resolve and route
the file reference. Its standalone fallback without FileDock remains plain text.
FileDock's `tests/csv_browser.py` now clicks a real SessionDock conversation link
through the resolver and FileDock node/hub, then exercises table/source switching,
copy, download, directory reopening and truncated CSV exports in Chromium.
