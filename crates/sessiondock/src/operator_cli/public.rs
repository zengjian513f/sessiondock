//! Render protocol session references. Provider data, messages and tool inputs
//! are opaque even when they contain keys such as "uid".
use super::{Client, Result};
pub(super) use crate::session_links::receipt::reference;
use crate::session_links::receipt::{output, scan};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) async fn render(client: &Client, command: &str, mut value: Value) -> Result<Value> {
    if client.legacy || value["identity"] == "sid" {
        return Ok(value);
    }
    // Older nodes can ignore the representation parameter during deployment.
    // Return the same CLI shape for a legacy and a current node.
    if command == "list" && value["sessions"].is_array() {
        return Ok(crate::session_links::public::list(value, "", ""));
    }
    if command == "search" && value["results"].is_array() {
        crate::session_links::public::search(&mut value, "", "");
        return Ok(value);
    }
    let mut names = client.addresses.borrow().clone();
    let mut ids = BTreeSet::new();
    if command == "resolve" {
        fn add_ref(row: &mut Value) {
            if let Some(address) = reference(row) {
                row["ref"] = json!(address);
            }
        }
        if let Some(session) = value.get_mut("session") {
            add_ref(session);
        }
        if let Some(rows) = value.get_mut("alternatives").and_then(Value::as_array_mut) {
            rows.iter_mut().for_each(add_ref);
        }
    }
    scan(&value, &mut ids, &mut names);
    if matches!(command, "stop" | "delete") {
        scan(&value["results"], &mut ids, &mut names);
    }
    if command == "trash" {
        scan(&value["items"], &mut ids, &mut names);
    }
    let raw_receipt = value["uid"].is_string() && value["raw"]["uid"] == value["uid"];
    let missing = ids
        .iter()
        .filter(|id| !id.is_empty() && !names.contains_key(*id))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        let links = missing
            .iter()
            .map(|id| json!({"sid":id,"node":client.node.as_deref().unwrap_or("")}))
            .collect::<Vec<_>>();
        // A presentation lookup cannot turn an already accepted write into a failed submission.
        if let Ok(resolved) = client
            .post_global("/api/sessions/resolve", json!({"links":links,"exact":true}))
            .await
        {
            for (id, row) in missing
                .into_iter()
                .zip(resolved["results"].as_array().into_iter().flatten())
            {
                if let Some(reference) = reference(&row["session"]) {
                    names.insert(id.clone(), reference);
                }
            }
        }
    }
    if value["status"].is_string()
        && (value.get("requested").is_some()
            || value.get("session").is_some()
            || value.get("alternatives").is_some())
        && let Some(map) = value.as_object_mut()
    {
        map.remove("requested");
        map.remove("sid");
    }
    if matches!(command, "stop" | "delete")
        && let Some(rows) = value.get_mut("results")
    {
        output(rows, &names);
    }
    if command == "trash"
        && let Some(items) = value.get_mut("items")
    {
        output(items, &names);
    }
    if raw_receipt && let Some(raw) = value.get_mut("raw") {
        output(raw, &names);
    }
    output(&mut value, &names);
    Ok(value)
}
