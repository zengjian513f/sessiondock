# Native media

`media::{NativeImage, MediaStore, MediaBlob}` projects provider-recognized images
through private opaque URLs. Native history bytes are never returned inside
message JSON and are never modified.

## Recognition and grouping

Recognized embedded forms include Claude base64 sources, Codex/Grok image and
file blocks, and `data:image/...;base64,...` URLs. Supported MIME types are PNG,
JPEG, GIF, WebP, AVIF and BMP. Invalid or unsupported candidates are ignored so
readable surrounding text remains.

Claude preserves separate content-block events. Codex and Grok keep their
content array in one event and add `[图片]` only when no text remains. Typed media
is retained independently of this display grouping.

DELTA (BUG-20261210-033927-f549dd): Codex completed `image_gen.generation`
extension items with inline PNG results appear in the main conversation, including
when the turn's tools are folded. The native rollout supplies the bytes
through the usual opaque media URL. In an active SDK turn, the bridge's
`imageGeneration` item joins that history event by native item ID. Tool
outputs retain their own media. The browser exercises live and persisted
display, reload and full-size image opening on node and Hub.
[Codex history browser](../tests/codex_sdk_history_gap_browser.py)

Tool result strings and nested stringified envelopes are searched recursively
without SessionDock-specific depth, candidate-count or replay-work quotas.
Ordinary user text is not image authority.

## File references

File references are registered lazily through the selected session's file
service. Registration passes the original reference so path
handling performs percent decoding exactly once. Relative paths resolve,
`file://` references use their parsed path, and symlinks and hard links
are followed. Local reads do not require a configured file root. HTTP(S) URLs
are returned as external image references for the browser to load directly;
the server does not fetch or proxy them.

History captures the file version used for a descriptor. Replacement before a
GET yields a retryable conflict instead of serving a different version.

## Size and cache behavior

One decoded image may be at most
32 MiB. Base64 input is bounded by the corresponding encoded length before
decode. There are no additional reference-count, batch-byte, dimension,
pixel-count, animation-frame or container-parser size admission rules.

The materialized blob cache defaults to 128 MiB and 512 entries. Those
values govern eviction only. Response ownership may temporarily keep more bytes
alive. Concurrent GETs are allowed to finish even when cached entries are
borrowed or retention targets are exceeded.

Format inspection is best effort metadata. A browser or client remains the
decoder; inability to derive width and height does not turn otherwise accepted
bytes into a session or media admission error.

Image fields use the first matching source and alias priority. Base64
decoding accepts trailing-bit and complete-group padding forms.

## Continuation and errors

The initial history display includes a bounded transport slice and issues an
opaque continuation cursor when more typed images exist for that event.
Continuation eventually exposes every image and is bound to the same view
version. Page targets group the response and do not cap the message's media.

Unknown, expired or wrong-view tokens fail without exposing source paths.
Changed sources produce a conflict/retry response. The public response sets the
stored MIME, `nosniff` and private no-store caching headers.

Synthetic Chromium coverage lives in `tests/media_*_browser.py`.
