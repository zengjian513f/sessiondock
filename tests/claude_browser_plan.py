"""SessionDock's Claude Code browser acceptance by user operation."""

OPERATIONS = {
    "Create, start, stop, attach and take over": (
        "claude_ownership_browser", "session_start_sdk_browser", "sdk_start_stop_browser",
        "session_mode_controls_browser", "new_session_model_browser", "startup_claude_browser",
        "session_stop_browser", "lifecycle_browser", "terminal_claim_browser",
        "session_start_menu_browser", "session_start_preference_browser",
        "sdk_create_list_browser", "sdk_cli_availability_browser", "pending_create_discard_browser",
    ),
    "CLI input, prompts, interruption and recovered sends": (
        "send_browser", "send_claude_tabs_browser", "send_claude_returned_browser",
        "cli_menus_browser", "question_browser", "attachment_resume_browser",
        "send_suggestion_browser", "turn_state_browser",
    ),
    "SDK conversations, tools, approvals, questions and usage": (
        "claude_sdk_browser", "native_sdk_hub_browser", "sdk_outbox_browser",
        "sdk_attachment_display_browser", "native_sdk_receipt_browser",
    ),
    "SDK settings, queue control, reconnect and restart": (
        "native_sdk_selection_browser", "native_sdk_queue_browser", "native_sdk_recovery_browser",
        "native_sdk_rename_browser", "sdk_hosted_recovery_browser", "sdk_writers_browser",
        "native_sdk_resources_browser", "session_view_preference_browser", "process_activity_browser",
    ),
    "Native history, continuation, rewind and tools": (
        "claude_continuation_browser", "claude_explicit_rewind_browser", "session_continue_browser",
        "history_browser", "history_pages_browser", "rich_tools_browser", "search_browser",
        "session_deep_link_browser", "media_continuation_browser", "rewind_cli_browser",
    ),
    "Session files, copy, move, trash and restore": (
        "session_files_browser", "session_clone_browser", "session_tree_delete_browser",
        "session_bundle_browser", "session_transfer_sources_browser", "trash_browser",
    ),
}

SUITE_ARGS = {
    "sdk_start_stop_browser": ("--sources", "claude"),
    "sdk_create_list_browser": ("--sources", "claude"),
    "session_start_menu_browser": ("--sources", "claude"),
    "session_start_preference_browser": ("--sources", "claude"),
    "session_view_preference_browser": ("--sources", "claude"),
    "cli_menus_browser": ("--sources", "claude"),
    "session_mode_controls_browser": ("--sources", "claude"),
    "sdk_attachment_display_browser": ("--sources", "claude"),
    "sdk_outbox_browser": ("--only", "claude"),
    "native_sdk_receipt_browser": ("--sources", "claude"),
    "native_sdk_queue_browser": ("--claude-only",),
    "native_sdk_recovery_browser": ("--sources", "claude"),
    "native_sdk_selection_browser": ("--sources", "claude"),
    "native_sdk_rename_browser": ("--sources", "claude"),
    "native_sdk_resources_browser": ("--sources", "claude"),
    "sdk_hosted_recovery_browser": ("--claude-only",),
}
