"""Remote CLI control receipts observed by a real Hub page on synthetic nodes."""
from playwright.sync_api import expect


def check_management(page, cmd, sdk_uid, pty_uid, sdk_node, cli_node):
    def sidebar(uid):
        return page.locator(f'#side .item[data-uid="{uid}"]')

    # These two Claude sessions belong to different nodes. Keep the parent's
    # native SID and node visible through the CLI read and the sidebar reload.
    cmd("parent", pty_uid, sdk_uid, "--node", cli_node.name)
    parent = cmd("parent", pty_uid)["nest_parent"]
    assert parent["node_id"] == sdk_node.nid and parent["source"] == "claude", parent
    tree = cmd("tree", sdk_uid, "--node", sdk_node.name)
    assert any(r["uid"] == pty_uid and r["parent_uid"] == sdk_uid for r in tree["sessions"]), tree
    page.reload(wait_until="domcontentloaded")
    sidebar(sdk_uid).click()
    page.wait_for_function("([uid, node]) => S.sessions.find(s=>s.uid===uid)?.nest_parent?.node_id===node",
                           arg=[pty_uid, sdk_node.nid])
    cmd("parent", pty_uid, "--clear")
    assert cmd("parent", pty_uid)["nest_parent"] is None
    assert cmd("group", pty_uid, "CLI operators")["group"] == "CLI operators"
    assert cmd("group", pty_uid)["group"] == "CLI operators"
    cmd("group", pty_uid, "--clear")

    title = "CLI renamed synthetic Claude"
    cmd("rename", sdk_uid, title)
    page.reload(wait_until="domcontentloaded")
    sidebar(sdk_uid).click()
    expect(sidebar(sdk_uid)).to_contain_text(title, timeout=15000)
    assert cmd("status", sdk_uid)["sdk"] is True

    cmd("send", sdk_uid, "-p", "approval", "--request-id", "manage-approval")
    approval = page.locator("[data-sdk-request]").filter(has_text="printf synthetic")
    expect(approval).to_be_visible(timeout=15000)
    pending = cmd("requests", sdk_uid)["requests"]
    request = next(r for r in pending if r["type"] == "approval" and r["input"]["command"] == "printf synthetic")
    assert cmd("stop", sdk_uid)["confirm_required"] is True
    assert any(r["key"] == request["key"] for r in cmd("requests", sdk_uid)["requests"])
    cmd("send", sdk_uid, "-p", "queued input to cancel", "--request-id", "manage-cancel")
    queued = page.locator(".sdk-queue [data-queue-id]").filter(has_text="queued input to cancel")
    expect(queued).to_be_visible(timeout=15000)
    item = next(r for r in cmd("queue", sdk_uid)["input_queue"] if r["request_id"] == "manage-cancel")
    cmd("queue", sdk_uid, "cancel", item["id"])
    expect(queued).to_have_count(0, timeout=15000)
    cmd("respond", sdk_uid, request["key"], "--result", '{"behavior":"deny"}')
    expect(page.locator(".sdk-live")).to_contain_text("Claude synthetic final approval", timeout=15000)

    # Observe a stopped history with no SDK tab selected. Neither CLI read
    # may cause a fresh provider launch, even when the history is resumable.
    sidebar(pty_uid).click()
    cmd("stop", sdk_uid, "--mode", "sdk", "--confirm")
    assert cmd("status", sdk_uid)["sdk"] is False
    assert cmd("requests", sdk_uid)["requests"] == []
    assert cmd("queue", sdk_uid)["uid"] == sdk_uid
    assert cmd("status", sdk_uid)["sdk"] is False
