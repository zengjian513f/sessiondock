# HTTP error codes

Find a response by HTTP status and JSON `code`. This index links the Rust files
where the scanner finds literal error codes. Dynamic codes and runtime messages
can differ. See the [router](../crates/sessiondock/src/api/mod.rs) and [error envelope](../crates/sessiondock/src/error.rs).

Run `python3 tests/error_codes.py --json` for extracted strings, handlers, line
numbers and route hints. Update this index with `python3 tests/error_codes.py --write`.

## 400 Bad Request

| Code | Sources |
| --- | --- |
| `attachment_interrupted` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `attachment_query` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `bad_body` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) |
| `caller_not_local` | [`api/launch_parent.rs`](../crates/sessiondock/src/api/launch_parent.rs) |
| `codex_sdk_empty` | [`api/codex_sdk.rs`](../crates/sessiondock/src/api/codex_sdk.rs) |
| `codex_sdk_unsupported` | [`api/codex_sdk.rs`](../crates/sessiondock/src/api/codex_sdk.rs) |
| `completion_failed` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `create_cwd_failed` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `cwd_missing` | [`api/exec.rs`](../crates/sessiondock/src/api/exec.rs) |
| `empty_audio` | [`voice/http.rs`](../crates/sessiondock/src/voice/http.rs) |
| `exec_input_missing` | [`exec_jobs.rs`](../crates/sessiondock/src/exec_jobs.rs) |
| `file_absolute_path_required` | [`files/boundary.rs`](../crates/sessiondock/src/files/boundary.rs) |
| `file_attachment_id` | [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `file_cwd_unavailable` | [`files/boundary.rs`](../crates/sessiondock/src/files/boundary.rs) |
| `file_directory_anchor_required` | [`files/mod.rs`](../crates/sessiondock/src/files/mod.rs) |
| `file_directory_required` | [`files/boundary.rs`](../crates/sessiondock/src/files/boundary.rs) |
| `file_image_required` | [`files/response.rs`](../crates/sessiondock/src/files/response.rs) |
| `file_invalid_pdf` | [`files/response.rs`](../crates/sessiondock/src/files/response.rs) |
| `file_media_reference_invalid` | [`files/references.rs`](../crates/sessiondock/src/files/references.rs) |
| `file_parent_not_directory` | [`files/boundary.rs`](../crates/sessiondock/src/files/boundary.rs) |
| `file_path_encoding` | [`files/boundary.rs`](../crates/sessiondock/src/files/boundary.rs) · [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `file_path_invalid` | [`files/boundary.rs`](../crates/sessiondock/src/files/boundary.rs) |
| `file_preview_unsupported` | [`files/response.rs`](../crates/sessiondock/src/files/response.rs) |
| `file_reference_invalid` | [`files/references.rs`](../crates/sessiondock/src/files/references.rs) |
| `file_reference_limit` | [`files/mod.rs`](../crates/sessiondock/src/files/mod.rs) |
| `file_required` | [`files/boundary.rs`](../crates/sessiondock/src/files/boundary.rs) |
| `file_root_not_directory` | [`files/boundary.rs`](../crates/sessiondock/src/files/boundary.rs) |
| `file_scope_invalid` | [`files/references.rs`](../crates/sessiondock/src/files/references.rs) |
| `file_upload_empty` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) · [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `invalid_attach` | [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |
| `invalid_audio_base64` | [`voice/http.rs`](../crates/sessiondock/src/voice/http.rs) |
| `invalid_audio_format` | [`voice/http.rs`](../crates/sessiondock/src/voice/http.rs) |
| `invalid_audit_request` | [`api/audit.rs`](../crates/sessiondock/src/api/audit.rs) |
| `invalid_body` | [`api/transfer/fence.rs`](../crates/sessiondock/src/api/transfer/fence.rs) |
| `invalid_bug_report` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) |
| `invalid_claim` | [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |
| `invalid_file_request` | [`api/files.rs`](../crates/sessiondock/src/api/files.rs) |
| `invalid_final_screen` | [`api/final_screen.rs`](../crates/sessiondock/src/api/final_screen.rs) |
| `invalid_history` | [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |
| `invalid_ime_ws` | [`api/ime.rs`](../crates/sessiondock/src/api/ime.rs) |
| `invalid_launch_request` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `invalid_lifecycle_request` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `invalid_metadata_batch` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `invalid_metadata_request` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `invalid_metadata_uid` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `invalid_path` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `invalid_purge` | [`api/trash.rs`](../crates/sessiondock/src/api/trash.rs) |
| `invalid_query` | [`api/read.rs`](../crates/sessiondock/src/api/read.rs) · [`api/trash.rs`](../crates/sessiondock/src/api/trash.rs) |
| `invalid_request` | [`api/native_sdk.rs`](../crates/sessiondock/src/api/native_sdk.rs) |
| `invalid_scope` | [`api/process_links.rs`](../crates/sessiondock/src/api/process_links.rs) |
| `invalid_scroll` | [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |
| `invalid_search_query` | [`api/search.rs`](../crates/sessiondock/src/api/search.rs) |
| `invalid_session_ref` | [`api/session_address.rs`](../crates/sessiondock/src/api/session_address.rs) |
| `invalid_stop_request` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `invalid_terminal_input` | [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |
| `invalid_trash_request` | [`api/trash.rs`](../crates/sessiondock/src/api/trash.rs) |
| `invalid_uid` | [`api/trash.rs`](../crates/sessiondock/src/api/trash.rs) |
| `invalid_voice_model` | [`voice/http.rs`](../crates/sessiondock/src/voice/http.rs) |
| `invalid_voice_ws` | [`api/voice.rs`](../crates/sessiondock/src/api/voice.rs) |
| `launch_adapter` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `launch_model` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `launch_parent_conflict` | [`api/launch_parent.rs`](../crates/sessiondock/src/api/launch_parent.rs) |
| `nest_conflict` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `nest_parent_missing` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `nest_parent_node` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `nest_parent_self` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `no_sessions` | [`api/trash.rs`](../crates/sessiondock/src/api/trash.rs) |
| `relations_kind` | [`api/relations.rs`](../crates/sessiondock/src/api/relations.rs) |
| `relations_self` | [`api/relations.rs`](../crates/sessiondock/src/api/relations.rs) |
| `relations_top_level` | [`api/relations.rs`](../crates/sessiondock/src/api/relations.rs) |
| `sdk_launch_missing_id` | [`api/codex_sdk_actions.rs`](../crates/sessiondock/src/api/codex_sdk_actions.rs) |
| `session_error` | [`sessions/index/mod.rs`](../crates/sessiondock/src/sessions/index/mod.rs) · [`sessions/pages.rs`](../crates/sessiondock/src/sessions/pages.rs) · [`sessions/views/parse.rs`](../crates/sessiondock/src/sessions/views/parse.rs) · [`sessions/views/select.rs`](../crates/sessiondock/src/sessions/views/select.rs) |
| `usage_settings` | [`api/agent_usage.rs`](../crates/sessiondock/src/api/agent_usage.rs) |
| `voice_realtime_required` | [`voice/http.rs`](../crates/sessiondock/src/voice/http.rs) |
| `websocket_required` | [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |

## 403 Forbidden

| Code | Sources |
| --- | --- |
| `cross_origin` | [`security.rs`](../crates/sessiondock/src/security.rs) |
| `cross_site` | [`security.rs`](../crates/sessiondock/src/security.rs) |
| `file_forbidden` | [`files/mod.rs`](../crates/sessiondock/src/files/mod.rs) |
| `file_private_dir_invalid` | [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `file_private_dir_permissions` | [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `file_root_immutable` | [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `file_special_forbidden` | [`files/boundary.rs`](../crates/sessiondock/src/files/boundary.rs) |
| `hub_unsupported` | [`security.rs`](../crates/sessiondock/src/security.rs) |
| `launch_parent_hub` | [`api/launch_parent.rs`](../crates/sessiondock/src/api/launch_parent.rs) |
| `local_only` | [`security.rs`](../crates/sessiondock/src/security.rs) |
| `media_native_scope` | [`media/descriptors.rs`](../crates/sessiondock/src/media/descriptors.rs) · [`media/native_media.rs`](../crates/sessiondock/src/media/native_media.rs) |
| `media_scope` | [`media/descriptors.rs`](../crates/sessiondock/src/media/descriptors.rs) · [`media/file_media.rs`](../crates/sessiondock/src/media/file_media.rs) · [`media/native_media.rs`](../crates/sessiondock/src/media/native_media.rs) |
| `nest_remote_hub` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `node_auth_required` | [`api/node_auth.rs`](../crates/sessiondock/src/api/node_auth.rs) · [`api/process_links.rs`](../crates/sessiondock/src/api/process_links.rs) |
| `node_peer_denied` | [`api/node_auth.rs`](../crates/sessiondock/src/api/node_auth.rs) |
| `relations_remote_hub` | [`api/relations.rs`](../crates/sessiondock/src/api/relations.rs) |
| `sdk_launch_local_only` | [`api/codex_sdk_actions.rs`](../crates/sessiondock/src/api/codex_sdk_actions.rs) |
| `session_error` | [`sessions/pages.rs`](../crates/sessiondock/src/sessions/pages.rs) · [`sessions/records/native_records/replay_source.rs`](../crates/sessiondock/src/sessions/records/native_records/replay_source.rs) · [`sessions/stamps.rs`](../crates/sessiondock/src/sessions/stamps.rs) · [`sessions/views/snapshot.rs`](../crates/sessiondock/src/sessions/views/snapshot.rs) |
| `terminal_disabled` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) |

## 404 Not Found

| Code | Sources |
| --- | --- |
| `agy_swarm_unavailable` | [`api/native_sdk.rs`](../crates/sessiondock/src/api/native_sdk.rs) |
| `attachment_missing` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `entry_not_found` | [`api/trash.rs`](../crates/sessiondock/src/api/trash.rs) |
| `exec_not_found` | [`exec_jobs.rs`](../crates/sessiondock/src/exec_jobs.rs) |
| `file_not_found` | [`files/media.rs`](../crates/sessiondock/src/files/media.rs) · [`files/mod.rs`](../crates/sessiondock/src/files/mod.rs) |
| `file_not_referenced` | [`files/media.rs`](../crates/sessiondock/src/files/media.rs) · [`files/mod.rs`](../crates/sessiondock/src/files/mod.rs) |
| `final_screen_not_found` | [`api/final_screen.rs`](../crates/sessiondock/src/api/final_screen.rs) |
| `launch_missing` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `media_not_found` | [`api/media.rs`](../crates/sessiondock/src/api/media.rs) |
| `nest_parent_missing` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `not_found` | [`api/ime.rs`](../crates/sessiondock/src/api/ime.rs) · [`api/mod.rs`](../crates/sessiondock/src/api/mod.rs) · [`api/native_sdk.rs`](../crates/sessiondock/src/api/native_sdk.rs) |
| `session_error` | [`api/files.rs`](../crates/sessiondock/src/api/files.rs) · [`sessions/index/graph.rs`](../crates/sessiondock/src/sessions/index/graph.rs) · [`sessions/index/snapshot.rs`](../crates/sessiondock/src/sessions/index/snapshot.rs) · [`sessions/mod.rs`](../crates/sessiondock/src/sessions/mod.rs) · [`sessions/pages.rs`](../crates/sessiondock/src/sessions/pages.rs) · [`sessions/search_support.rs`](../crates/sessiondock/src/sessions/search_support.rs) · [`sessions/views/parse.rs`](../crates/sessiondock/src/sessions/views/parse.rs) |
| `session_missing` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) · [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) · [`api/relations.rs`](../crates/sessiondock/src/api/relations.rs) |
| `session_not_found` | [`api/process_links.rs`](../crates/sessiondock/src/api/process_links.rs) |
| `submission_missing` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) · [`api/submission.rs`](../crates/sessiondock/src/api/submission.rs) |
| `terminal_missing` | [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |
| `unknown_client` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |

## 409 Conflict

| Code | Sources |
| --- | --- |
| `attachment_conflict` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `client_update_running` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `code` | [`hub/transfer.rs`](../crates/sessiondock/src/hub/transfer.rs) |
| `codex_sdk_idle` | [`api/codex_sdk.rs`](../crates/sessiondock/src/api/codex_sdk.rs) |
| `codex_sdk_request_gone` | [`api/codex_sdk.rs`](../crates/sessiondock/src/api/codex_sdk.rs) |
| `codex_sdk_thread_busy` | [`api/codex_sdk.rs`](../crates/sessiondock/src/api/codex_sdk.rs) |
| `draft_revision` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) |
| `exec_request_conflict` | [`exec_jobs.rs`](../crates/sessiondock/src/exec_jobs.rs) |
| `exec_running` | [`exec_jobs.rs`](../crates/sessiondock/src/exec_jobs.rs) |
| `file_ambiguous` | [`files/mod.rs`](../crates/sessiondock/src/files/mod.rs) |
| `file_attachment_dir` | [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `file_changed` | [`files/boundary.rs`](../crates/sessiondock/src/files/boundary.rs) · [`files/mod.rs`](../crates/sessiondock/src/files/mod.rs) · [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `file_keep_exhausted` | [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `freeze_instance_changed` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `grok_unified_read_only` | [`transfer/mod.rs`](../crates/sessiondock/src/transfer/mod.rs) |
| `kiro_cli_identity` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `kiro_cli_prepare` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `kiro_cli_release` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `launch_cwd_unknown` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `launch_identity` | [`api/files.rs`](../crates/sessiondock/src/api/files.rs) · [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `launch_identity_declared` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `launch_not_finished` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `launch_not_ready` | [`api/files.rs`](../crates/sessiondock/src/api/files.rs) |
| `launch_parent_missing` | [`api/launch_parent.rs`](../crates/sessiondock/src/api/launch_parent.rs) |
| `launch_source` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `media_changed` | [`media/file_media.rs`](../crates/sessiondock/src/media/file_media.rs) |
| `media_native_changed` | [`media/native_media.rs`](../crates/sessiondock/src/media/native_media.rs) |
| `move_cancelled` | [`hub/transfer.rs`](../crates/sessiondock/src/hub/transfer.rs) · [`transfer/coordination.rs`](../crates/sessiondock/src/transfer/coordination.rs) · [`transfer/frozen.rs`](../crates/sessiondock/src/transfer/frozen.rs) · [`transfer/transport.rs`](../crates/sessiondock/src/transfer/transport.rs) |
| `move_cleanup` | [`api/transfer.rs`](../crates/sessiondock/src/api/transfer.rs) |
| `move_cleanup_pending` | [`hub/transfer.rs`](../crates/sessiondock/src/hub/transfer.rs) |
| `move_conflict` | [`api/transfer/scp.rs`](../crates/sessiondock/src/api/transfer/scp.rs) · [`hub/transfer.rs`](../crates/sessiondock/src/hub/transfer.rs) · [`hub/transfer/transport.rs`](../crates/sessiondock/src/hub/transfer/transport.rs) · [`transfer/agy.rs`](../crates/sessiondock/src/transfer/agy.rs) · [`transfer/bundle.rs`](../crates/sessiondock/src/transfer/bundle.rs) · [`transfer/codex.rs`](../crates/sessiondock/src/transfer/codex.rs) · [`transfer/files.rs`](../crates/sessiondock/src/transfer/files.rs) · [`transfer/frozen.rs`](../crates/sessiondock/src/transfer/frozen.rs) · [`transfer/native.rs`](../crates/sessiondock/src/transfer/native.rs) · [`transfer/prefix.rs`](../crates/sessiondock/src/transfer/prefix.rs) · [`transfer/service.rs`](../crates/sessiondock/src/transfer/service.rs) |
| `move_cwd_mismatch` | [`transfer/environment.rs`](../crates/sessiondock/src/transfer/environment.rs) |
| `move_cwd_missing` | [`transfer/environment.rs`](../crates/sessiondock/src/transfer/environment.rs) · [`transfer/service.rs`](../crates/sessiondock/src/transfer/service.rs) |
| `move_format` | [`api/transfer.rs`](../crates/sessiondock/src/api/transfer.rs) · [`api/transfer/scp.rs`](../crates/sessiondock/src/api/transfer/scp.rs) · [`hub/transfer.rs`](../crates/sessiondock/src/hub/transfer.rs) · [`hub/transfer/transport.rs`](../crates/sessiondock/src/hub/transfer/transport.rs) · [`transfer/agy.rs`](../crates/sessiondock/src/transfer/agy.rs) · [`transfer/bundle.rs`](../crates/sessiondock/src/transfer/bundle.rs) · [`transfer/codex.rs`](../crates/sessiondock/src/transfer/codex.rs) · [`transfer/files.rs`](../crates/sessiondock/src/transfer/files.rs) · [`transfer/json_bytes.rs`](../crates/sessiondock/src/transfer/json_bytes.rs) · [`transfer/mod.rs`](../crates/sessiondock/src/transfer/mod.rs) · [`transfer/moving.rs`](../crates/sessiondock/src/transfer/moving.rs) · [`transfer/transport.rs`](../crates/sessiondock/src/transfer/transport.rs) |
| `move_group_incomplete` | [`transfer/agy.rs`](../crates/sessiondock/src/transfer/agy.rs) · [`transfer/codex.rs`](../crates/sessiondock/src/transfer/codex.rs) · [`transfer/codex_tools.rs`](../crates/sessiondock/src/transfer/codex_tools.rs) · [`transfer/files.rs`](../crates/sessiondock/src/transfer/files.rs) · [`transfer/native.rs`](../crates/sessiondock/src/transfer/native.rs) |
| `move_group_unsupported` | [`api/transfer.rs`](../crates/sessiondock/src/api/transfer.rs) · [`hub/transfer.rs`](../crates/sessiondock/src/hub/transfer.rs) · [`transfer/agy.rs`](../crates/sessiondock/src/transfer/agy.rs) · [`transfer/bundle.rs`](../crates/sessiondock/src/transfer/bundle.rs) · [`transfer/codex.rs`](../crates/sessiondock/src/transfer/codex.rs) · [`transfer/files.rs`](../crates/sessiondock/src/transfer/files.rs) · [`transfer/selection.rs`](../crates/sessiondock/src/transfer/selection.rs) |
| `move_identity` | [`transfer/agy.rs`](../crates/sessiondock/src/transfer/agy.rs) · [`transfer/codex.rs`](../crates/sessiondock/src/transfer/codex.rs) · [`transfer/service.rs`](../crates/sessiondock/src/transfer/service.rs) |
| `move_inventory` | [`bin/sessiondock-transfer.rs`](../crates/sessiondock/src/bin/sessiondock-transfer.rs) · [`transfer/service.rs`](../crates/sessiondock/src/transfer/service.rs) |
| `move_native_unsupported` | [`transfer/agy/catalog.rs`](../crates/sessiondock/src/transfer/agy/catalog.rs) · [`transfer/droid.rs`](../crates/sessiondock/src/transfer/droid.rs) · [`transfer/native.rs`](../crates/sessiondock/src/transfer/native.rs) |
| `move_node_unavailable` | [`api/transfer.rs`](../crates/sessiondock/src/api/transfer.rs) · [`hub/transfer.rs`](../crates/sessiondock/src/hub/transfer.rs) |
| `move_path` | [`transfer/agy.rs`](../crates/sessiondock/src/transfer/agy.rs) · [`transfer/codex.rs`](../crates/sessiondock/src/transfer/codex.rs) · [`transfer/environment.rs`](../crates/sessiondock/src/transfer/environment.rs) · [`transfer/files.rs`](../crates/sessiondock/src/transfer/files.rs) |
| `move_plan_stale` | [`api/transfer.rs`](../crates/sessiondock/src/api/transfer.rs) · [`api/transfer/fence.rs`](../crates/sessiondock/src/api/transfer/fence.rs) · [`hub/transfer.rs`](../crates/sessiondock/src/hub/transfer.rs) · [`hub/transfer/transport.rs`](../crates/sessiondock/src/hub/transfer/transport.rs) · [`transfer/agy.rs`](../crates/sessiondock/src/transfer/agy.rs) · [`transfer/bundle.rs`](../crates/sessiondock/src/transfer/bundle.rs) · [`transfer/codex.rs`](../crates/sessiondock/src/transfer/codex.rs) · [`transfer/droid.rs`](../crates/sessiondock/src/transfer/droid.rs) · [`transfer/environment.rs`](../crates/sessiondock/src/transfer/environment.rs) · [`transfer/files.rs`](../crates/sessiondock/src/transfer/files.rs) · [`transfer/moving.rs`](../crates/sessiondock/src/transfer/moving.rs) · [`transfer/names.rs`](../crates/sessiondock/src/transfer/names.rs) · [`transfer/native.rs`](../crates/sessiondock/src/transfer/native.rs) · [`transfer/prefix.rs`](../crates/sessiondock/src/transfer/prefix.rs) · [`transfer/selection.rs`](../crates/sessiondock/src/transfer/selection.rs) · [`transfer/service.rs`](../crates/sessiondock/src/transfer/service.rs) |
| `move_platform` | [`transfer/bundle.rs`](../crates/sessiondock/src/transfer/bundle.rs) · [`transfer/files.rs`](../crates/sessiondock/src/transfer/files.rs) · [`transfer/service.rs`](../crates/sessiondock/src/transfer/service.rs) |
| `move_recovery_required` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) · [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) · [`hub/transfer.rs`](../crates/sessiondock/src/hub/transfer.rs) · [`hub/transfer/transport.rs`](../crates/sessiondock/src/hub/transfer/transport.rs) · [`transfer/environment.rs`](../crates/sessiondock/src/transfer/environment.rs) · [`transfer/moving.rs`](../crates/sessiondock/src/transfer/moving.rs) · [`transfer/names.rs`](../crates/sessiondock/src/transfer/names.rs) · [`transfer/native.rs`](../crates/sessiondock/src/transfer/native.rs) · [`transfer/prefix.rs`](../crates/sessiondock/src/transfer/prefix.rs) · [`transfer/service.rs`](../crates/sessiondock/src/transfer/service.rs) |
| `move_reference_unsupported` | [`transfer/code_mode.rs`](../crates/sessiondock/src/transfer/code_mode.rs) · [`transfer/codex_tools.rs`](../crates/sessiondock/src/transfer/codex_tools.rs) · [`transfer/service.rs`](../crates/sessiondock/src/transfer/service.rs) |
| `move_root_mismatch` | [`transfer/bundle.rs`](../crates/sessiondock/src/transfer/bundle.rs) |
| `move_selection_empty` | [`transfer/selection.rs`](../crates/sessiondock/src/transfer/selection.rs) |
| `move_session_locked` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) · [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) · [`api/native_sdk.rs`](../crates/sessiondock/src/api/native_sdk.rs) · [`api/transfer/fence.rs`](../crates/sessiondock/src/api/transfer/fence.rs) · [`transfer/frozen.rs`](../crates/sessiondock/src/transfer/frozen.rs) |
| `move_session_running` | [`api/transfer.rs`](../crates/sessiondock/src/api/transfer.rs) |
| `move_shared_storage` | [`transfer/bundle.rs`](../crates/sessiondock/src/transfer/bundle.rs) |
| `move_transport_unavailable` | [`transfer/transport.rs`](../crates/sessiondock/src/transfer/transport.rs) |
| `move_verify` | [`transfer/group.rs`](../crates/sessiondock/src/transfer/group.rs) · [`transfer/service.rs`](../crates/sessiondock/src/transfer/service.rs) |
| `nest_parent_cycle` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `not_found` | [`transfer/group.rs`](../crates/sessiondock/src/transfer/group.rs) |
| `record_index` | [`transfer/service.rs`](../crates/sessiondock/src/transfer/service.rs) |
| `report_result_unknown` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) · [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `request_conflict` | [`api/codex_sdk.rs`](../crates/sessiondock/src/api/codex_sdk.rs) |
| `run_state_unknown` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `sdk_launch_parent_unknown` | [`runtime/sdk_spawn.rs`](../crates/sessiondock/src/runtime/sdk_spawn.rs) |
| `sdk_session_busy` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) · [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |
| `session_busy` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `session_error` | [`sessions/index/graph.rs`](../crates/sessiondock/src/sessions/index/graph.rs) · [`sessions/index/snapshot.rs`](../crates/sessiondock/src/sessions/index/snapshot.rs) · [`sessions/media_projection.rs`](../crates/sessiondock/src/sessions/media_projection.rs) · [`sessions/native_input.rs`](../crates/sessiondock/src/sessions/native_input.rs) · [`sessions/native_media.rs`](../crates/sessiondock/src/sessions/native_media.rs) · [`sessions/pages.rs`](../crates/sessiondock/src/sessions/pages.rs) · [`sessions/records/native_records/replay_source.rs`](../crates/sessiondock/src/sessions/records/native_records/replay_source.rs) · [`sessions/scope.rs`](../crates/sessiondock/src/sessions/scope.rs) · [`sessions/views/parse.rs`](../crates/sessiondock/src/sessions/views/parse.rs) · [`sessions/views/snapshot.rs`](../crates/sessiondock/src/sessions/views/snapshot.rs) |
| `session_owner_unknown` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `shell_env_unconfigured` | [`api/shell_env.rs`](../crates/sessiondock/src/api/shell_env.rs) |
| `stale_build` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `stop_superseded` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `takeover_incomplete` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `takeover_superseded` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `terminal_binding_unavailable` | [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |
| `tree_delete_refused` | [`api/trash_tree.rs`](../crates/sessiondock/src/api/trash_tree.rs) |
| `unsupported_source` | [`transfer/native.rs`](../crates/sessiondock/src/transfer/native.rs) |

## 410 Gone

| Code | Sources |
| --- | --- |
| `exec_output_expired` | [`exec_jobs.rs`](../crates/sessiondock/src/exec_jobs.rs) |
| `session_error` | [`sessions/pages.rs`](../crates/sessiondock/src/sessions/pages.rs) |

## 413 Payload Too Large

| Code | Sources |
| --- | --- |
| `audio_size_invalid` | [`voice/http.rs`](../crates/sessiondock/src/voice/http.rs) |
| `body_too_large` | [`api/audit.rs`](../crates/sessiondock/src/api/audit.rs) · [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) · [`api/files.rs`](../crates/sessiondock/src/api/files.rs) · [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) · [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) · [`api/session_address.rs`](../crates/sessiondock/src/api/session_address.rs) · [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) · [`api/transfer/fence.rs`](../crates/sessiondock/src/api/transfer/fence.rs) · [`security.rs`](../crates/sessiondock/src/security.rs) |
| `file_image_budget` | [`files/response.rs`](../crates/sessiondock/src/files/response.rs) |
| `file_raw_budget` | [`files/response.rs`](../crates/sessiondock/src/files/response.rs) |
| `file_upload_too_large` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) · [`api/files.rs`](../crates/sessiondock/src/api/files.rs) · [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `session_error` | [`sessions/pages.rs`](../crates/sessiondock/src/sessions/pages.rs) · [`sessions/views/parse.rs`](../crates/sessiondock/src/sessions/views/parse.rs) |
| `terminal_input_too_large` | [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |
| `too_many_events` | [`api/audit.rs`](../crates/sessiondock/src/api/audit.rs) |

## 414 Uri Too Long

| Code | Sources |
| --- | --- |
| `uri_too_long` | [`security.rs`](../crates/sessiondock/src/security.rs) |

## 500 Internal Server Error

| Code | Sources |
| --- | --- |
| `attachment_headers_invalid` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `bug_report_failed` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) |
| `completion_failed` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `exec_storage_failed` | [`exec_jobs.rs`](../crates/sessiondock/src/exec_jobs.rs) |
| `file_headers_invalid` | [`api/files.rs`](../crates/sessiondock/src/api/files.rs) |
| `file_io` | [`api/files.rs`](../crates/sessiondock/src/api/files.rs) |
| `file_worker_failed` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) · [`api/files.rs`](../crates/sessiondock/src/api/files.rs) |
| `invalid_identity` | [`api/launch_parent.rs`](../crates/sessiondock/src/api/launch_parent.rs) |
| `live_failed` | [`api/runtime.rs`](../crates/sessiondock/src/api/runtime.rs) |
| `metadata_worker_failed` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) |
| `move_io` | [`api/transfer.rs`](../crates/sessiondock/src/api/transfer.rs) · [`api/transfer/fence.rs`](../crates/sessiondock/src/api/transfer/fence.rs) · [`api/transfer/scp.rs`](../crates/sessiondock/src/api/transfer/scp.rs) · [`hub/transfer.rs`](../crates/sessiondock/src/hub/transfer.rs) · [`transfer/mod.rs`](../crates/sessiondock/src/transfer/mod.rs) |
| `move_native_database` | [`transfer/native.rs`](../crates/sessiondock/src/transfer/native.rs) |
| `process_report_failed` | [`api/process_links.rs`](../crates/sessiondock/src/api/process_links.rs) |
| `reader_failed` | [`state.rs`](../crates/sessiondock/src/state.rs) |
| `response_read` | [`api/session_address.rs`](../crates/sessiondock/src/api/session_address.rs) |
| `runtime_encoding` | [`api/runtime.rs`](../crates/sessiondock/src/api/runtime.rs) |
| `search_failed` | [`api/search.rs`](../crates/sessiondock/src/api/search.rs) |
| `session_error` | [`sessions/index/mod.rs`](../crates/sessiondock/src/sessions/index/mod.rs) · [`sessions/index/titles.rs`](../crates/sessiondock/src/sessions/index/titles.rs) · [`sessions/mod.rs`](../crates/sessiondock/src/sessions/mod.rs) · [`sessions/pages.rs`](../crates/sessiondock/src/sessions/pages.rs) · [`sessions/publish.rs`](../crates/sessiondock/src/sessions/publish.rs) · [`sessions/views/body.rs`](../crates/sessiondock/src/sessions/views/body.rs) · [`sessions/views/cache.rs`](../crates/sessiondock/src/sessions/views/cache.rs) · [`sessions/views/parse.rs`](../crates/sessiondock/src/sessions/views/parse.rs) · [`sessions/views/snapshot.rs`](../crates/sessiondock/src/sessions/views/snapshot.rs) |
| `submission_read_failed` | [`api/submission.rs`](../crates/sessiondock/src/api/submission.rs) |
| `syntax_unavailable` | [`api/syntax.rs`](../crates/sessiondock/src/api/syntax.rs) |
| `trash_encoding` | [`api/trash.rs`](../crates/sessiondock/src/api/trash.rs) |
| `trash_failed` | [`api/trash.rs`](../crates/sessiondock/src/api/trash.rs) |
| `usage_read_failed` | [`api/codex_sdk.rs`](../crates/sessiondock/src/api/codex_sdk.rs) |

## 501 Not Implemented

| Code | Sources |
| --- | --- |
| `bug_report_disabled` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) |
| `codex_sdk_disabled` | [`api/codex_sdk.rs`](../crates/sessiondock/src/api/codex_sdk.rs) |
| `conversation_disabled` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) · [`api/codex_sdk.rs`](../crates/sessiondock/src/api/codex_sdk.rs) · [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `exec_disabled` | [`api/exec.rs`](../crates/sessiondock/src/api/exec.rs) |
| `exec_unsupported` | [`exec_jobs.rs`](../crates/sessiondock/src/exec_jobs.rs) |
| `files_disabled` | [`api/files.rs`](../crates/sessiondock/src/api/files.rs) |
| `files_jobs_disabled` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) · [`api/files.rs`](../crates/sessiondock/src/api/files.rs) |
| `media_files_disabled` | [`sessions/media_projection.rs`](../crates/sessiondock/src/sessions/media_projection.rs) |
| `metadata_disabled` | [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) · [`runtime/sdk_spawn.rs`](../crates/sessiondock/src/runtime/sdk_spawn.rs) |
| `native_sdk_disabled` | [`api/native_sdk.rs`](../crates/sessiondock/src/api/native_sdk.rs) |
| `not_implemented` | [`api/audit.rs`](../crates/sessiondock/src/api/audit.rs) · [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) · [`api/native_sdk.rs`](../crates/sessiondock/src/api/native_sdk.rs) · [`api/trash.rs`](../crates/sessiondock/src/api/trash.rs) · [`api/trash_tree.rs`](../crates/sessiondock/src/api/trash_tree.rs) · [`error.rs`](../crates/sessiondock/src/error.rs) |
| `terminal_disabled` | [`api/final_screen.rs`](../crates/sessiondock/src/api/final_screen.rs) · [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |
| `unsupported_history` | [`sessions/history.rs`](../crates/sessiondock/src/sessions/history.rs) · [`sessions/index/graph.rs`](../crates/sessiondock/src/sessions/index/graph.rs) · [`sessions/index/snapshot.rs`](../crates/sessiondock/src/sessions/index/snapshot.rs) · [`sessions/index/summary/mod.rs`](../crates/sessiondock/src/sessions/index/summary/mod.rs) · [`sessions/scope.rs`](../crates/sessiondock/src/sessions/scope.rs) · [`sessions/views/parse.rs`](../crates/sessiondock/src/sessions/views/parse.rs) · [`transfer/droid.rs`](../crates/sessiondock/src/transfer/droid.rs) |
| `voice_input_unconfigured` | [`api/voice.rs`](../crates/sessiondock/src/api/voice.rs) · [`voice/http.rs`](../crates/sessiondock/src/voice/http.rs) |
| `voice_provider_unconfigured` | [`voice/http.rs`](../crates/sessiondock/src/voice/http.rs) |
| `web_ime_unconfigured` | [`api/ime.rs`](../crates/sessiondock/src/api/ime.rs) |

## 503 Service Unavailable

| Code | Sources |
| --- | --- |
| `attachment_storage` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `bug_report_failed` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) |
| `bug_report_sdk_unavailable` | [`api/bug_report.rs`](../crates/sessiondock/src/api/bug_report.rs) |
| `cancelled` | [`state.rs`](../crates/sessiondock/src/state.rs) · [`voice/http.rs`](../crates/sessiondock/src/voice/http.rs) |
| `codex_sdk_storage` | [`api/codex_sdk.rs`](../crates/sessiondock/src/api/codex_sdk.rs) |
| `codex_sdk_unavailable` | [`api/codex_sdk.rs`](../crates/sessiondock/src/api/codex_sdk.rs) |
| `conversation_send` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `conversation_start` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) |
| `conversation_storage` | [`api/conversation.rs`](../crates/sessiondock/src/api/conversation.rs) · [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `cwd_check_failed` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `exec_unavailable` | [`exec_jobs.rs`](../crates/sessiondock/src/exec_jobs.rs) |
| `file_attachment_id` | [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `file_io` | [`api/files.rs`](../crates/sessiondock/src/api/files.rs) · [`files/mod.rs`](../crates/sessiondock/src/files/mod.rs) |
| `file_random_unavailable` | [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `file_trash_id` | [`files/write.rs`](../crates/sessiondock/src/files/write.rs) |
| `freeze_failed` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `freeze_resume_failed` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `kiro_observation` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `lifecycle_operation_unknown` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `lifecycle_response` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `media_busy` | [`api/media.rs`](../crates/sessiondock/src/api/media.rs) |
| `media_unavailable` | [`media/file_media.rs`](../crates/sessiondock/src/media/file_media.rs) |
| `process_control_unavailable` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) |
| `process_scan_unavailable` | [`api/lifecycle.rs`](../crates/sessiondock/src/api/lifecycle.rs) · [`api/runtime.rs`](../crates/sessiondock/src/api/runtime.rs) |
| `reader_busy` | [`state.rs`](../crates/sessiondock/src/state.rs) |
| `runtime_closed` | [`api/trash.rs`](../crates/sessiondock/src/api/trash.rs) |
| `runtime_unavailable` | [`api/runtime.rs`](../crates/sessiondock/src/api/runtime.rs) · [`api/trash.rs`](../crates/sessiondock/src/api/trash.rs) |
| `search_cancelled` | [`api/search.rs`](../crates/sessiondock/src/api/search.rs) |
| `search_closed` | [`api/search.rs`](../crates/sessiondock/src/api/search.rs) |
| `service_shutting_down` | [`ime.rs`](../crates/sessiondock/src/ime.rs) |
| `session_error` | [`sessions/index/graph.rs`](../crates/sessiondock/src/sessions/index/graph.rs) · [`sessions/index/names.rs`](../crates/sessiondock/src/sessions/index/names.rs) · [`sessions/index/walk.rs`](../crates/sessiondock/src/sessions/index/walk.rs) · [`sessions/index/watch.rs`](../crates/sessiondock/src/sessions/index/watch.rs) · [`sessions/mod.rs`](../crates/sessiondock/src/sessions/mod.rs) · [`sessions/native_input.rs`](../crates/sessiondock/src/sessions/native_input.rs) · [`sessions/pages.rs`](../crates/sessiondock/src/sessions/pages.rs) · [`sessions/records/native_records.rs`](../crates/sessiondock/src/sessions/records/native_records.rs) · [`sessions/records/native_records/replay_source.rs`](../crates/sessiondock/src/sessions/records/native_records/replay_source.rs) · [`sessions/stamps.rs`](../crates/sessiondock/src/sessions/stamps.rs) · [`sessions/views/cache.rs`](../crates/sessiondock/src/sessions/views/cache.rs) · [`sessions/views/parse.rs`](../crates/sessiondock/src/sessions/views/parse.rs) · [`sessions/views/snapshot.rs`](../crates/sessiondock/src/sessions/views/snapshot.rs) |
| `shutdown` | [`api/audit.rs`](../crates/sessiondock/src/api/audit.rs) · [`api/files.rs`](../crates/sessiondock/src/api/files.rs) · [`api/media.rs`](../crates/sessiondock/src/api/media.rs) · [`api/metadata.rs`](../crates/sessiondock/src/api/metadata.rs) · [`api/runtime.rs`](../crates/sessiondock/src/api/runtime.rs) · [`api/terminal.rs`](../crates/sessiondock/src/api/terminal.rs) |
| `watch_closed` | [`observe.rs`](../crates/sessiondock/src/observe.rs) |
